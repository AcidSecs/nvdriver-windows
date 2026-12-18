//! Private WDDM process objects. Their client and Device handles belong to a
//! distinct server. Nothing here accepts an escape or an inline control ID.
pub mod transport;
use super::{rm_class, RmServer};
use crate::mmu::activation::{Handles, Request, ASSOCIATE, QUERY, RESERVE};
use nv_win_abi::NvStatus;

/// 14011DA10, 140106D30. Supplied by the RM execution and lock owner
/// under the server lock, never decoded from the control packet.
pub trait Execution {
    fn context_present(&self) -> bool;
    fn selected(&self) -> u32;
    fn current_token(&self) -> u64;
    fn lock_owner(&self, index: u32) -> u64;
}

fn admitted(e: &impl Execution) -> bool {
    if !e.context_present() {
        return false;
    }
    let mut mask = e.selected();
    if mask == 0 {
        return false;
    }
    let token = e.current_token();
    while mask != 0 {
        if e.lock_owner(mask.trailing_zeros()) != token {
            return false;
        }
        mask &= mask - 1;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Channel,
    Embedded,
}

/// Transport and remaining process resources owned by the adapter.
/// Control forwarding is synchronous, including in/out packet mutations.
pub trait Provider: Execution + transport::Transport {
    /// F80, F81 of the Device's GPU.
    fn forwarding(&self, owner: Handles) -> (bool, bool);
    /// None when there is no transport context. Otherwise the F81 bit
    /// of the request GPU, which need not be the Device's GPU.
    fn request_gpu(&mut self, owner: Handles) -> Option<bool>;
    fn forward(
        &mut self,
        route: Route,
        owner: Handles,
        command: u32,
        packet: &mut [u8],
    ) -> NvStatus;
    fn submit(&mut self, request: Request<'_>) -> NvStatus;
}

/// One private namespace per server, shared by registrations. Keep this
/// in nonpaged storage. The public escape dispatcher has its own server.
pub struct Namespace {
    server: RmServer,
}

impl Namespace {
    /// For zero-filled nonpaged allocation, before the first client.
    pub fn init_zeroed(&mut self) {
        self.server.init_zeroed();
    }

    /// Enter a root handle assigned by the private client allocator.
    pub fn client(&mut self, client: u32) -> Result<(), NvStatus> {
        if client == 0 {
            return Err(NvStatus::INVALID_CLIENT);
        }
        self.server.alloc_root(client).map(|_| ())
    }

    pub fn device(&mut self, owner: Handles, params: &mut [u8; 56]) -> Result<(), NvStatus> {
        if owner.device == 0 {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        self.server
            .alloc_va_object(
                owner.client,
                owner.client,
                owner.device,
                rm_class::NV01_DEVICE_0,
                params,
            )
            .map(|_| ())
    }

    pub fn free(&mut self, client: u32, handle: u32) -> NvStatus {
        self.server.free_object(client, handle)
    }

    /// 14196028B, 140E344F3, 140E33F71. The wrapper rejects these
    /// transitions before RM dispatch, without inventing an RM status.
    /// The 0104 release is exempt.
    pub fn dispatch(
        &mut self,
        request: Request<'_>,
        provider: &mut impl Provider,
    ) -> Option<NvStatus> {
        transport::dispatch(provider, request, |provider, request| {
            self.local(request, provider)
        })
    }

    fn local(&mut self, request: Request<'_>, provider: &mut impl Provider) -> Option<NvStatus> {
        if matches!(
            request,
            Request::Allocate { .. }
                | Request::Associate { .. }
                | Request::Control {
                    command: RESERVE | QUERY,
                    ..
                }
        ) && transport::blocked(provider)
        {
            return None;
        }
        Some(match request {
            Request::Allocate {
                owner,
                handle,
                class: rm_class::FERMI_VASPACE_A,
                packet,
            } => {
                match self.server.alloc_va_object(
                    owner.client,
                    owner.device,
                    handle,
                    rm_class::FERMI_VASPACE_A,
                    packet,
                ) {
                    Ok(_) => NvStatus::OK,
                    Err(e) => e,
                }
            }
            Request::Associate {
                owner,
                command: ASSOCIATE,
                packet,
            } => self.associate(owner, packet, provider),
            Request::Free {
                owners,
                handle,
                class: rm_class::FERMI_VASPACE_A,
            } => {
                let mut result = NvStatus::OK;
                for row in owners {
                    let st = self.free(row.client, handle);
                    if result == NvStatus::OK {
                        result = st;
                    }
                }
                result
            }
            other => provider.submit(other),
        })
    }

    // 14040CAD0 -> 140849240. Lookup is scoped to the actual Device's
    // client and parent. Assignment itself does not enforce VA lookup mode.
    fn associate(
        &mut self,
        owner: Handles,
        packet: &mut [u8; 4],
        provider: &mut impl Provider,
    ) -> NvStatus {
        let server = &mut self.server;
        let invalid = NvStatus::INVALID_OBJECT_HANDLE;
        let Ok(device) = server.object_index(owner.client, owner.device) else {
            return invalid;
        };
        if server.objects[device].class_id != rm_class::NV01_DEVICE_0 {
            return invalid;
        }
        if !admitted(provider) {
            return NvStatus::INVALID_LOCK_STATE;
        }
        let handle = u32::from_le_bytes(*packet);
        if handle == 0 {
            return NvStatus::INVALID_ARGUMENT;
        }
        let Ok(index) = server.object_index(owner.client, handle) else {
            return invalid;
        };
        let va = server.objects[index];
        if va.class_id != rm_class::FERMI_VASPACE_A
            || va.h_parent != owner.device
            || server.objects[device].va.is_some()
        {
            return invalid;
        }
        let Some(reference) = va.va else {
            return invalid;
        };
        // The live VA object already holds one reference. Every owner
        // consumes a slot, so retaining it cannot overflow a DWORD.
        server.objects[device].va = Some(reference);
        if let Err(e) = server.spaces.retain(reference) {
            server.objects[device].va = None;
            return e;
        }
        let (channel, embedded) = provider.forwarding(owner);
        if !channel && !embedded {
            return NvStatus::OK;
        }
        // This is deliberately after publication. A transport error leaves
        // the Device assigned. Its destructor releases the reference.
        let route = match provider.request_gpu(owner) {
            Some(true) => Route::Embedded,
            Some(false) => Route::Channel,
            None => return NvStatus::INSUFFICIENT_RESOURCES,
        };
        provider.forward(route, owner, ASSOCIATE, packet)
    }
}

#[cfg(test)]
mod tests;
