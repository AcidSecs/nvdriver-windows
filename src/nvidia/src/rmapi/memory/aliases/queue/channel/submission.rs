//! 14197FA1A..FA34. Keep the CPU binding, token and member window
//! borrowed for the lifetime of this cold controller. No submission
//! or completion follows from the scheduling request alone.
use super::{Channel, Services};
use crate::{
    rmapi::memory::windows,
    scheduler::{controller, schedule::Outcome},
};

pub trait Tracking: Services {
    /// Synchronous DWORD store in the pinned channel's tracking area.
    fn store_credit(&mut self, address: u64, value: u32);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Ownership,
    Window,
    Layout(controller::Error),
}

/// The single-member ordinary controller borrows both owners. Quiesce
/// any external consumers before ending the borrow and retiring either.
#[must_use]
pub struct Controller<'a> {
    channel: &'a Channel,
    windows: &'a windows::Owner<'a>,
    state: controller::State,
    outcome: Outcome,
}

impl Controller<'_> {
    pub fn state(&self) -> &controller::State {
        &self.state
    }
    pub fn channel(&self) -> &Channel {
        self.channel
    }
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }
    /// Even a successful control cannot supply a missing register.
    pub fn doorbell_mapped(&self) -> bool {
        self.state.flags & 0x20 != 0
            && self.state.token != 0
            && self
                .windows
                .submission_window(0)
                .is_some_and(|base| self.state.doorbell == base + 0x90)
    }
}

impl Channel {
    /// After successful view setup, initialize the owned GP/PB once.
    /// Reinitialization would overwrite producer and tracking state.
    #[inline(never)]
    pub fn start_controller<'a>(
        &'a mut self,
        p: &mut impl Tracking,
        windows: &'a windows::Owner<'a>,
        options: u32,
        real_time: bool,
    ) -> Result<Controller<'a>, Error> {
        let q = &self.queue;
        let b = &q.buffer;
        let g = q.geometry.ok_or(Error::Ownership)?;
        if self.initialized
            || !self.cpu_bound()
            || q.requested_handle() != Some(self.handle)
            || self.children.bindings().is_none()
            || b.ring_cpu == 0
            || b.ring_gpu == 0
            || b.ring_cpu.checked_add(u64::from(g.tracking)) != Some(b.cpu)
            || b.ring_gpu.checked_add(u64::from(g.tracking)) != Some(b.gpu)
            || b.ring_cpu.checked_add(u64::from(g.logical)).is_none()
            || b.ring_gpu.checked_add(u64::from(g.logical)).is_none()
        {
            return Err(Error::Ownership);
        }
        let profile = windows.profile();
        let (base, inline) = if profile.bits & (1 << 43) != 0 {
            (
                windows.controller_base(0).ok_or(Error::Window)?,
                self.children.token_address().ok_or(Error::Ownership)?,
            )
        } else {
            (0, 0)
        };
        let source = controller::Source {
            userd: self.userd_cpu,
            entries: g.entries,
            gp_cpu: b.ring_cpu,
            gp_gpu: b.ring_gpu,
        };
        let config = controller::Config {
            profile,
            member: 0,
            inline,
            alternate: self.auxiliary.mapped,
            external: false,
            rows: q.rows,
            bytes: q.logical,
            tracking_cpu: b.cpu,
            tracking_gpu: b.gpu,
        };
        let mut state = controller::State::default();
        state
            .initialize(
                source,
                Some(config),
                |_, _| base,
                |address, value| p.store_credit(address, value),
            )
            .map_err(Error::Layout)?;
        self.initialized = true;
        let outcome = self
            .request_schedule(p, options, real_time)
            .ok_or(Error::Ownership)?;
        Ok(Controller {
            channel: self,
            windows,
            state,
            outcome,
        })
    }
}
