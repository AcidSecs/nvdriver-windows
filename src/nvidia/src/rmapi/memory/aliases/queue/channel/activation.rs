//! Physical channel virtual +10, 14197F960 through queue storage.
//! The owner pins the adapter tables through the membership test.
//! Queue publication alone never sets the outer wrapper's ready bit.
use super::{token, Auxiliary};
use crate::{
    rmapi::memory::{
        aliases::{
            buffer::{Membership, Route},
            queue::{self, Queue, Storage},
            Adapter,
        },
        Policy,
    },
    scheduler::matrix::{Fields, MEMBERS},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub member: bool,
    pub bypass: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Members,
    Token(token::Failure),
    Queue(queue::Error),
}

impl Fields {
    /// DFFFC0 visits the four identity comparisons per physical member.
    /// The descriptor and H.48 decide whether a miss promotes this channel.
    pub fn activation(
        &mut self,
        policy: Policy,
        members: &[Membership],
        descriptor: u32,
        engine: u32,
    ) -> Result<Decision, Error> {
        if members.len() > MEMBERS {
            return Err(Error::Members);
        }
        let member = members.iter().any(|row| row.contains(policy));
        let promote = if self.flags & 1 != 0 {
            descriptor & 0x4000 == 0
        } else {
            self.flags & 0x400 != 0
        };
        if !member && promote {
            self.flags |= 0x40;
        }
        let bypass = descriptor & 0x0208_0000 != 0 && self.flags & 0x0100_0000 != 0 || engine == 0;
        Ok(Decision { member, bypass })
    }
}

/// The group and the optional token belong to the channel even when
/// queue creation fails. They are transferred to Channel::new together.
pub struct Activation<'a> {
    pub fields: &'a mut Fields,
    pub auxiliary: &'a mut Auxiliary,
    pub members: &'a [Membership],
    pub engine: u32,
}

impl Activation<'_> {
    /// Ordinary single-client BDC80 followed by E49D70 storage. Both
    /// bypasses precede acquisition. On error retire any returned Queue
    /// before withdrawing the token. No automatic retry or rollback here.
    #[inline(never)]
    pub fn prepare(
        self,
        mut request: queue::Request,
        adapter: &Adapter,
        route: Route<'_>,
        tokens: &mut impl token::Provider,
        storage: &mut impl Storage,
    ) -> (Option<Queue>, Result<Decision, Error>) {
        let decision = match self.fields.activation(
            adapter.policy,
            self.members,
            request.sizing.descriptor_flags,
            self.engine,
        ) {
            Ok(decision) if !decision.bypass => decision,
            other => return (None, other),
        };
        if let Err(error) =
            self.auxiliary
                .bind_token(tokens, adapter, core::slice::from_ref(&request.channel))
        {
            return (None, Err(Error::Token(error)));
        }
        request.sizing = self.fields.queue_sizing(request.sizing);
        let (queue, result) = request.prepare(storage, adapter, route);
        (Some(queue), result.map(|()| decision).map_err(Error::Queue))
    }
}
