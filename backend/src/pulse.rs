//! Short-lived Pulse connections for server-owned groups and diagnostic formats.
//! The mainloop and all callbacks stay on the calling blocking worker.
use crate::protocol::{Failure, OptExt, Result, fail, unknown};
use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::{
    Context, FlagSet, State,
    introspect::{Introspector, ModuleInfo, SinkInfo, SinkInputInfo, SourceInfo},
};
use pulse::mainloop::standard::Mainloop;
use pulse::operation::{Operation, State as OperationState};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

pub struct Session {
    context: Context,
    mainloop: Mainloop,
    deadline: Instant,
}

fn unavailable() -> Failure {
    Failure::new("pulse_unavailable", "Could not inspect the audio server")
}

impl Session {
    pub fn connect() -> Result<Self> {
        let mainloop = Mainloop::new().ok_or_else(unavailable)?;
        let mut context =
            Context::new(&mainloop, "Omarchy Audio Control").ok_or_else(unavailable)?;
        context
            .connect(None, FlagSet::NOAUTOSPAWN, None)
            .map_err(|_| unavailable())?;
        let mut session = Self {
            context,
            mainloop,
            deadline: Instant::now() + Duration::from_secs(20),
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while session.context.get_state() != State::Ready {
            session.step(deadline)?;
        }
        Ok(session)
    }

    fn step(&mut self, deadline: Instant) -> Result<()> {
        if Instant::now() >= deadline.min(self.deadline)
            || matches!(self.context.get_state(), State::Failed | State::Terminated)
        {
            return Err(unavailable());
        }
        self.mainloop
            .prepare(Some(pulse::time::MicroSeconds(20_000)))
            .and_then(|_| self.mainloop.poll())
            .and_then(|_| self.mainloop.dispatch())
            .map(|_| ())
            .map_err(|_| unavailable())
    }

    fn finish<T: ?Sized>(&mut self, mut op: Operation<T>, mutation: bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut_err =
            || Failure::unknown("The audio server did not confirm the output group change");
        while op.get_state() == OperationState::Running {
            if let Err(err) = self.step(deadline) {
                op.cancel();
                return Err(if mutation { mut_err() } else { err });
            }
        }
        if op.get_state() != OperationState::Done {
            return Err(if mutation { mut_err() } else { unavailable() });
        }
        Ok(())
    }

    fn call<T: Default, O: ?Sized>(
        &mut self,
        mutation: bool,
        start: impl FnOnce(Introspector, Rc<RefCell<T>>) -> Operation<O>,
    ) -> Result<T> {
        if self.context.get_state() != State::Ready || Instant::now() >= self.deadline {
            return Err(unavailable());
        }
        let slot = Rc::new(RefCell::new(T::default()));
        let op = start(self.context.introspect(), slot.clone());
        self.finish(op, mutation)?;
        Ok(std::mem::take(&mut *slot.borrow_mut()))
    }

    fn list<T, O: ?Sized>(
        &mut self,
        start: impl FnOnce(Introspector, Rc<RefCell<List<T>>>) -> Operation<O>,
    ) -> Result<Vec<T>> {
        let list = self.call(false, start)?;
        if list.complete && !list.failed {
            Ok(list.values)
        } else {
            Err(unavailable())
        }
    }

    pub fn sinks(&mut self) -> Result<Vec<SinkInfo<'static>>> {
        self.list(|i, cb| {
            i.get_sink_info_list(move |x| cb.borrow_mut().push(x, 512, SinkInfo::to_owned))
        })
    }
    pub fn sources(&mut self) -> Result<Vec<SourceInfo<'static>>> {
        self.list(|i, cb| {
            i.get_source_info_list(move |x| cb.borrow_mut().push(x, 512, SourceInfo::to_owned))
        })
    }
    pub fn modules(&mut self) -> Result<Vec<ModuleInfo<'static>>> {
        self.list(|i, cb| {
            i.get_module_info_list(move |x| cb.borrow_mut().push(x, 1024, ModuleInfo::to_owned))
        })
    }
    pub fn sink_inputs(&mut self) -> Result<Vec<SinkInputInfo<'static>>> {
        self.list(|i, cb| {
            i.get_sink_input_info_list(move |x| {
                cb.borrow_mut().push(x, 4096, SinkInputInfo::to_owned)
            })
        })
    }

    pub fn unmute_sink_input(&mut self, index: u32) -> Result<()> {
        let ok = self.call(true, |mut i, cb| {
            i.set_sink_input_mute(index, false, Some(Box::new(move |v| *cb.borrow_mut() = v)))
        })?;
        if ok {
            Ok(())
        } else {
            fail("group_failed", "Could not restore output group playback")
        }
    }

    pub fn in_use(&mut self, sink: &SinkInfo<'_>) -> Result<bool> {
        let default: String = self
            .call(false, |i, cb| {
                i.get_server_info(move |info| {
                    *cb.borrow_mut() =
                        Some(info.default_sink_name.as_deref().unwrap_or("").to_owned());
                })
            })?
            .ok_or_else(unavailable)?;
        Ok(sink.name.as_deref() == Some(default.as_str())
            || self.sink_inputs()?.iter().any(|i| i.sink == sink.index))
    }

    pub fn load(&mut self, arguments: &str) -> Result<u32> {
        self.call(true, |mut i, cb| {
            i.load_module("module-combine-sink", arguments, move |id| {
                *cb.borrow_mut() = Some(id)
            })
        })?
        .filter(|&id| id != pulse::def::INVALID_INDEX)
        .or_fail("group_failed", "Could not create the output group")
    }

    pub fn unload(&mut self, id: u32) -> Result<()> {
        if self.call(true, |mut i, cb| {
            i.unload_module(id, move |ok| *cb.borrow_mut() = ok)
        })? {
            Ok(())
        } else {
            unknown("Could not confirm output group removal")
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

struct List<T> {
    values: Vec<T>,
    complete: bool,
    failed: bool,
}
impl<T> Default for List<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            complete: false,
            failed: false,
        }
    }
}
impl<T> List<T> {
    fn push<S>(&mut self, item: ListResult<S>, limit: usize, map: impl FnOnce(S) -> T) {
        match item {
            ListResult::Item(v) if self.values.len() < limit => self.values.push(map(v)),
            ListResult::End => self.complete = true,
            _ => self.failed = true,
        }
    }
}
