//! Whole-request admission with a first-in, first-out queue per resource (not yet written).

use std::future::Future;
use std::pin::Pin;

use crate::charge::Charge;
use crate::manager::{Manager, Reservation};
use crate::refusal::Refusal;

/// The future [`Blocking::run`] returns.
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Where [`Manager::admit`] runs the work that may block.
pub trait Blocking: Send + Sync {
    /// Runs `job` where blocking is allowed; the future is ready once it has run.
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture;
}

impl Manager {
    /// Admits a request for the whole of `charge`, or makes it wait (not yet written).
    ///
    /// # Errors
    ///
    /// A [`Refusal`] with the numbers.
    pub async fn admit(
        &self,
        _charge: &Charge,
        _give_up: impl Future<Output = ()>,
    ) -> Result<Reservation, Refusal> {
        todo!()
    }
}
