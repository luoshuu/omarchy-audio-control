//! Finite microphone probes. The clip stays in memory and disappears when the
//! owner closes, the service exits, or the graph/source identity changes.
use crate::native::{self, Graph, Handle, Identity, Node};
use crate::protocol::{OptExt, Result, fail};
use crate::routing::{self, Direction};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;

const CLIP_BYTES: usize = 48000 * 5 * 2; // Five seconds of mono s16 audio.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Continue,
    Stop,
    Discard,
}

fn verified_source<'a>(graph: &'a Graph, identity: &Identity) -> Result<&'a Node> {
    let source = native::validate_identity(graph, identity)?;
    if source.audio.muted != Some(false)
        || !routing::endpoint_available(graph, source, Direction::Recording)
    {
        return fail("invalid_target", "Select an unmuted microphone");
    }
    Ok(source)
}

pub async fn run(
    record: bool,
    native: &Handle,
    identity: Option<Identity>,
    clip: Vec<u8>,
    mut cancel: watch::Receiver<Control>,
) -> Result<Vec<u8>> {
    match *cancel.borrow() {
        Control::Discard => return Ok(Vec::new()),
        Control::Stop => return Ok(clip),
        Control::Continue => (),
    }
    let mut cmd = Command::new(if record { "pw-record" } else { "pw-play" });
    let props = if record {
        "--properties=application.id=ssupt.audio-control node.name=omarchy_audio_test media.name=Microphone-test node.dont-fallback=true node.dont-move=true"
    } else {
        "--properties=application.id=ssupt.audio-control node.name=omarchy_audio_test media.name=Microphone-test"
    };
    cmd.args([
        "--raw",
        "--rate=48000",
        "--channels=1",
        "--format=s16",
        props,
    ])
    .stderr(Stdio::null())
    .kill_on_drop(true)
    .process_group(0);
    let parent = std::process::id() as i32;
    // SAFETY: async-signal-safe calls ensure a daemon crash stops the child even across the pre-prctl race.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::other("Microphone supervisor exited"));
            }
            Ok(())
        });
    }
    // Subscribe before inspecting/spawning so a mute or disconnect during startup is never missed.
    let mut graph = native.subscribe();
    let initial = graph.borrow_and_update().clone();
    if !initial.ready {
        return fail("source_changed", "Microphone or audio graph changed");
    }
    let source = identity
        .as_ref()
        .map(|id| verified_source(&initial, id))
        .transpose()?;
    if record {
        let src = source.or_fail("invalid_params", "Microphone identity is required")?;
        cmd.args([
            format!("--target={}", src.serial),
            "--sample-count=240000".into(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    } else {
        if clip.len() < 2 || clip.len() > CLIP_BYTES || clip.len() % 2 != 0 {
            return fail("no_clip", "Record a microphone test before playing it");
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::null());
    }
    let mut child = cmd.arg("-").spawn()?;
    let pid = child.id().unwrap() as i32;
    let (mut stdout, mut stdin) = (child.stdout.take(), child.stdin.take());
    let mut data = Vec::new();
    let transfer = async {
        if let Some(out) = stdout.as_mut() {
            out.take(CLIP_BYTES as u64).read_to_end(&mut data).await?;
        }
        if let Some(inp) = stdin.as_mut() {
            inp.write_all(&clip).await?;
            inp.shutdown().await?;
        }
        Ok::<_, std::io::Error>(())
    };
    let disconnected = async {
        loop {
            let live = graph.borrow_and_update().clone();
            if !live.ready
                || identity
                    .as_ref()
                    .is_some_and(|id| verified_source(&live, id).is_err())
            {
                return;
            }
            if graph.changed().await.is_err() {
                return;
            }
        }
    };
    tokio::pin!(disconnected);
    let cancelled = tokio::select! {
        r = transfer => match r {
            Ok(()) => false,
            Err(_) if *cancel.borrow() != Control::Continue => true,
            Err(_) => {
                drop(stdin);
                return kill_and_fail(&mut child, pid, "test_failed", "Microphone test could not finish").await;
            }
        },
        _ = cancel.changed() => true,
        _ = &mut disconnected => return kill_and_fail(&mut child, pid, "source_changed", "Microphone or audio graph changed").await,
        _ = tokio::time::sleep(Duration::from_secs(8)) => return kill_and_fail(&mut child, pid, "timeout", "Microphone test timed out").await,
    };
    let stopped = *cancel.borrow();
    drop(stdin);
    if cancelled || (record && data.len() == CLIP_BYTES) {
        finish_cancel(&mut child, pid).await?;
    } else {
        tokio::select! {
            status = child.wait() => if !status?.success() { return fail("test_failed", "Microphone test could not finish"); },
            _ = cancel.changed() => finish_cancel(&mut child, pid).await?,
            _ = &mut disconnected => return kill_and_fail(&mut child, pid, "source_changed", "Audio graph changed during playback").await,
            _ = tokio::time::sleep(Duration::from_secs(8)) => return kill_and_fail(&mut child, pid, "timeout", "Microphone playback timed out").await,
        }
    }
    if stopped == Control::Discard || *cancel.borrow() == Control::Discard {
        return Ok(Vec::new());
    }
    if record {
        data.truncate(data.len() / 2 * 2);
        if data.len() < 2 {
            return fail("empty_clip", "No microphone samples were recorded");
        }
        Ok(data)
    } else {
        Ok(clip)
    }
}

async fn finish_cancel(child: &mut tokio::process::Child, pid: i32) -> Result<()> {
    // SAFETY: owned, unreaped child process group.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    child.wait().await?;
    Ok(())
}

async fn kill_and_fail<T>(
    child: &mut tokio::process::Child,
    pid: i32,
    code: &str,
    msg: &str,
) -> Result<T> {
    finish_cancel(child, pid).await?;
    fail(code, msg)
}
