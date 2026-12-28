//! Microphone session ownership, admission, cancellation and clip publication.
use super::{Busy, Service};
use crate::files::FileLock;
use crate::microphone::{self, Control};
use crate::native::Identity;
use crate::protocol::{Request, ResExt, Result, fail};
use crate::storage;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::watch;

crate::params!(
    Start { owner: String, record: bool, identity: Option<Identity> },
    Stop { owner: String, discard: bool },
);

#[derive(Default)]
pub(super) struct Session {
    owner: String,
    connection: Option<u64>,
    clip: Vec<u8>,
    cancel: Option<watch::Sender<Control>>,
    pending_owner: Option<String>,
    pending_connection: Option<u64>,
}
impl Session {
    fn clip_state(&self) -> &'static str {
        if self.clip.is_empty() {
            "idle"
        } else {
            "ready"
        }
    }
    fn clear_clip(&mut self) {
        self.clip.fill(0);
        self.clip = Vec::new();
    }
    fn signal(&self, discard: bool) {
        if let Some(cancel) = &self.cancel {
            cancel.send_modify(|c| {
                if discard {
                    *c = Control::Discard;
                } else if *c == Control::Continue {
                    *c = Control::Stop;
                }
            });
        }
    }
}

impl Service {
    fn publish_microphone(&self, owner: &str, phase: &str, error: &str) {
        self.update_state(|s| {
            s["microphone"] = json!({"owner": owner, "state": phase, "error": error});
        });
    }

    fn finish_stop(
        &self,
        mut session: tokio::sync::MutexGuard<'_, Session>,
        discard: bool,
        signal_cancel: bool,
    ) {
        if discard {
            session.clear_clip();
            session.connection = None;
        }
        if session.cancel.is_some() {
            if signal_cancel {
                session.signal(discard);
            }
        } else if discard {
            let owner = session.owner.clone();
            drop(session);
            self.publish_microphone(&owner, "idle", "");
        }
    }

    pub(super) async fn stop_microphone(&self, owner: Option<&str>, discard: bool) {
        let mut session = self.microphone.lock().await;
        if let Some(pending) = session.pending_owner.as_deref() {
            let match_pending = owner.is_none_or(|o| o == pending);
            if owner.is_none_or(|o| o == session.owner) && discard {
                session.clear_clip();
                if owner.is_none() {
                    session.connection = None;
                }
            }
            if match_pending {
                session.signal(discard);
            }
            return;
        }
        if owner.is_some_and(|o| session.owner != o) {
            return;
        }
        self.finish_stop(session, discard, true);
    }

    pub(super) async fn stop_microphone_for_connection(&self, connection: u64) {
        let session = self.microphone.lock().await;
        if session.pending_connection == Some(connection) {
            session.signal(true);
        }
        if session.connection != Some(connection) {
            return;
        }
        let signal = session.pending_owner.is_none();
        self.finish_stop(session, true, signal);
    }

    pub(super) async fn stop_microphone_if_idle(&self) {
        let session = self.microphone.lock().await;
        if *self.users.borrow() == 0 {
            self.finish_stop(session, true, true);
        }
    }

    fn abort_pending(&self, session: &mut Session) -> (String, &'static str) {
        (
            session.cancel,
            session.pending_owner,
            session.pending_connection,
        ) = (None, None, None);
        (session.owner.clone(), session.clip_state())
    }

    pub(super) async fn start_microphone(
        self: &Arc<Self>,
        request: &Request,
        connection: Option<u64>,
    ) -> Result<Value> {
        let params: Start = request.params()?;
        if !storage::is_valid_id(&params.owner, 128) {
            return fail("invalid_params", "Invalid microphone owner");
        }
        if self.draining.load(Ordering::SeqCst) {
            return fail("disconnected", "Audio service is stopping");
        }
        let native = self.native()?.clone();
        let tx = self
            .mutation
            .clone()
            .try_lock_owned()
            .map_fail("busy", "Another audio operation is active")?;
        let check_clip = |session: &Session| {
            if params.record || (session.owner == params.owner && !session.clip.is_empty()) {
                Ok(())
            } else {
                fail("no_clip", "Record a microphone test first")
            }
        };
        let receiver = {
            let mut session = self.microphone.lock().await;
            if session.cancel.is_some() || session.pending_owner.is_some() {
                return fail("busy", "A microphone test is active");
            }
            check_clip(&session)?;
            let (cancel, rx) = watch::channel(Control::Continue);
            session.cancel = Some(cancel);
            session.pending_owner = Some(params.owner.clone());
            session.pending_connection = connection;
            rx
        };
        self.set_operation("microphone");
        self.publish_microphone(&params.owner, "starting", "");
        let prepared = async {
            let lock = FileLock::mutation().await?;
            if self.draining.load(Ordering::SeqCst) {
                return fail("disconnected", "Audio service is stopping");
            }
            let mut session = self.microphone.lock().await;
            if *receiver.borrow() != Control::Continue {
                return fail("cancelled", "Microphone test was cancelled before starting");
            }
            check_clip(&session)?;
            (session.pending_owner, session.pending_connection) = (None, None);
            let clip = if params.record {
                session.clear_clip();
                Vec::new()
            } else {
                session.clip.clone()
            };
            session.owner = params.owner.clone();
            session.connection = connection;
            Ok((lock, clip))
        }
        .await;
        let (lock, clip) = match prepared {
            Ok(v) => v,
            Err(err) => {
                let (owner, state) = self.abort_pending(&mut *self.microphone.lock().await);
                self.set_operation("");
                self.publish_microphone(&owner, state, "");
                return Err(err);
            }
        };
        let phase = if params.record {
            "recording"
        } else {
            "playing"
        };
        self.publish_microphone(&params.owner, phase, "");
        let service = self.clone();
        tokio::spawn(async move {
            let (_tx, _lock, _busy) = (tx, lock, Busy(&service));
            let result =
                microphone::run(params.record, &native, params.identity, clip, receiver).await;
            let mut session = service.microphone.lock().await;
            let discarded = session
                .cancel
                .as_ref()
                .is_some_and(|c| *c.borrow() == Control::Discard);
            session.cancel = None;
            let error = result
                .as_ref()
                .err()
                .map(|e| e.message.clone())
                .unwrap_or_default();
            if discarded || (params.record && result.is_err()) {
                session.clear_clip();
                if discarded {
                    session.connection = None;
                }
            } else if let Ok(clip) = result {
                session.clip = clip;
            }
            let clip_state = session.clip_state();
            drop((_lock, _busy, _tx));
            service.publish_microphone(&params.owner, clip_state, &error);
            drop(session);
        });
        Ok(json!({"started": true}))
    }

    pub(super) async fn stop_microphone_request(&self, request: &Request) -> Result<Value> {
        let params: Stop = request.params()?;
        if !storage::is_valid_id(&params.owner, 128) {
            return fail("invalid_params", "Invalid microphone owner");
        }
        self.stop_microphone(Some(&params.owner), params.discard)
            .await;
        Ok(json!({"stopping": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_late_stop_cannot_undo_discard() {
        let service = Service::new().unwrap();
        let (cancel, receiver) = watch::channel(Control::Continue);
        {
            let mut session = service.microphone.lock().await;
            session.owner = "closing-window".into();
            session.clip = vec![1, 2];
            session.cancel = Some(cancel);
        }
        service.stop_microphone(Some("closing-window"), true).await;
        service.stop_microphone(Some("closing-window"), false).await;
        assert_eq!(*receiver.borrow(), Control::Discard);
        assert!(service.microphone.lock().await.clip.is_empty());
    }

    #[tokio::test]
    async fn connection_close_discards_owned_session_and_clip() {
        let service = Service::new().unwrap();
        let (cancel, receiver) = watch::channel(Control::Continue);
        {
            let mut session = service.microphone.lock().await;
            session.owner = "advanced-window".into();
            session.connection = Some(7);
            session.clip = vec![9, 8, 7];
            session.cancel = Some(cancel);
        }
        // Unrelated connection must not affect session.
        service.connection_closed(99).await;
        assert_eq!(*receiver.borrow(), Control::Continue);
        assert_eq!(service.microphone.lock().await.clip.len(), 3);
        // Owning connection disconnect must discard clip and signal Discard.
        service.connection_closed(7).await;
        assert_eq!(*receiver.borrow(), Control::Discard);
        let session = service.microphone.lock().await;
        assert!(session.clip.is_empty());
        assert_eq!(session.clip.capacity(), 0);
        assert_eq!(session.connection, None);
    }
}
