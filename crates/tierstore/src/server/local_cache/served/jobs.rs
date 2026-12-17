//! The admission of a job's trees as one request (section 5a.3 of
//! `docs/design/resource-budgets.md`): a job is the sources of one agent's run and attempt, each
//! a tree; the holds and the opens of every tree the job names are one charge of the resource
//! manager, all or none, so a job never holds one tree while it waits for another, and two jobs
//! never wait on each other's holds.
//!
//! The first tree of a job asks the manager for the job ([`tierstore_limits::Manager::job`]) and
//! waits for it until its deadline; a tree of the job that comes while the job waits is added to
//! its request, in place ([`tierstore_limits::Job::grow`]), and is given its part when the job is
//! granted, or the job's refusal. A tree that comes once the job was granted is admitted at once
//! or refused at once, within the admission limits ([`tierstore_limits::Manager::try_reserve`]): it
//! never waits behind its own job, nor does a tree that comes once the tree that asked for the job
//! ended unanswered. If that tree ends first, the trees added to the job are told so
//! ([`NotAdmitted::Dropped`]). A job is known for as long as a session of one of its trees lives.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};

use tierstore_limits::{Charge, Job, Manager, Refusal, Reservation, Why};
use tokio::sync::oneshot;

use super::lock;

/// A job's name: the directory of its sources (`mount-provider/<agent>/<run>[/a<attempt>]`), the
/// path of a source less its index.
pub(super) fn job_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(job, _)| job)
}

/// What a tree waiting for its job is sent: its part of the job's grant, or the job's refusal.
type Part = Result<Reservation, Refusal>;

/// A tree added to a waiting job: its charge, and where its part goes.
type Added = (Charge, oneshot::Sender<Part>);

/// One job's request, while a session of one of its trees lives.
struct Slot {
    job: Job,
    /// The trees added to the job while it waited: each one's charge and where its part goes.
    /// None once the tree that asked for the job was answered or ended: no tree is added then.
    waiting: Mutex<Option<Vec<Added>>>,
}

/// The trees added to a job while the tree that asked for it waits. Dropped with that tree, it
/// drops where their parts go, so each is told the job will not be answered.
struct Answers<'a>(&'a Slot);

impl Answers<'_> {
    /// The trees added, and no more of them from now on.
    fn close(&self) -> Vec<Added> {
        lock(&self.0.waiting).take().unwrap_or_default()
    }
}

impl Drop for Answers<'_> {
    fn drop(&mut self) {
        drop(self.close());
    }
}

/// What a session keeps of its job: while one lives, a later tree of the job is admitted at once
/// or refused at once.
pub(in crate::server) struct Member {
    /// Kept, not read: the job is known while it lives.
    _slot: Option<Arc<Slot>>,
}

/// Why a tree of a job was not admitted.
#[derive(Debug)]
pub(super) enum NotAdmitted {
    /// The manager refused the job, or the tree once its job was granted.
    Refused(Refusal),
    /// The mount that was waiting for the job ended before it was answered.
    Dropped,
}

/// The jobs known now, by name.
#[derive(Default)]
pub(super) struct Jobs {
    by_name: Mutex<HashMap<String, Weak<Slot>>>,
    /// A test's pause of each admitted mount before its opens, run on a blocking thread.
    #[cfg(test)]
    pause: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// What a tree of a job does.
enum Role {
    /// It asks for the job.
    Ask(Arc<Slot>),
    /// It was added to the job's request and waits for its part.
    Wait(Arc<Slot>, oneshot::Receiver<Part>),
    /// Its job was granted: it is admitted at once or refused.
    Now(Arc<Slot>),
}

impl Jobs {
    /// Admits a tree whose charge is `charge` as part of the job `job` (none: the tree is a job of
    /// its own), on `manager`, the first tree of the job waiting until `give_up` at most (module
    /// docs): the tree's part, and what its session keeps of the job.
    ///
    /// # Errors
    /// [`NotAdmitted::Refused`] with the manager's refusal of the job (or of the tree, once the
    /// job was granted: [`Why::Full`] with its numbers); [`NotAdmitted::Dropped`] when the tree
    /// asking for the job ended first.
    pub(super) async fn admit(
        &self,
        job: Option<&str>,
        manager: &Manager,
        charge: Charge,
        give_up: impl Future<Output = ()>,
    ) -> Result<(Reservation, Member), NotAdmitted> {
        let Some(name) = job else {
            let alone = manager.admit(&charge, give_up).await;
            return alone
                .map(|part| (part, Member { _slot: None }))
                .map_err(NotAdmitted::Refused);
        };
        match self.role(name, manager, charge) {
            Role::Ask(slot) => {
                let answers = Answers(&slot);
                let mut all = slot.job.admit(give_up).await;
                send(&mut all, answers.close());
                drop(answers);
                all.map(|mine| (mine, Member { _slot: Some(slot) }))
                    .map_err(NotAdmitted::Refused)
            }
            Role::Wait(slot, part) => match part.await {
                Ok(Ok(part)) => Ok((part, Member { _slot: Some(slot) })),
                Ok(Err(refusal)) => Err(NotAdmitted::Refused(refusal)),
                Err(_) => Err(NotAdmitted::Dropped),
            },
            Role::Now(slot) => match manager.try_reserve(&charge) {
                Ok(part) => Ok((part, Member { _slot: Some(slot) })),
                Err(over) => Err(NotAdmitted::Refused(over.refusal(Why::Full))),
            },
        }
    }

    /// Pauses each mount admitted from now on in `pause`, before its opens.
    #[cfg(test)]
    pub(super) fn pause_admitted(&self, pause: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.pause) = Some(pause);
    }

    /// Runs the test's pause of an admitted mount, if any.
    #[cfg(test)]
    pub(super) async fn admitted(&self) {
        let pause = lock(&self.pause).clone();
        if let Some(pause) = pause {
            let _ran = crate::blocking::busy::spawn_blocking(move || pause()).await;
        }
    }

    /// What the job `name` needs now, while it is known.
    #[cfg(test)]
    pub(super) fn charge(&self, name: &str) -> Option<Charge> {
        let slot = lock(&self.by_name).get(name).and_then(Weak::upgrade)?;
        Some(slot.job.charge())
    }

    /// What the tree of the job `name` whose charge is `charge` does, under the jobs' lock and the
    /// job's: so a tree added to a waiting job is in the list of trees sent their parts before
    /// the job's grant can be sent.
    fn role(&self, name: &str, manager: &Manager, charge: Charge) -> Role {
        let mut by_name = lock(&self.by_name);
        if let Some(slot) = by_name.get(name).and_then(Weak::upgrade) {
            let mut waiting = lock(&slot.waiting);
            let Some(added) = waiting.as_mut().filter(|_| slot.job.grow(&charge)) else {
                drop(waiting);
                return Role::Now(slot);
            };
            let (to, part) = oneshot::channel();
            added.push((charge, to));
            drop(waiting);
            return Role::Wait(slot, part);
        }
        by_name.retain(|_, slot| slot.strong_count() > 0);
        let slot = Arc::new(Slot {
            job: manager.job(&charge),
            waiting: Mutex::new(Some(Vec::new())),
        });
        by_name.insert(name.to_owned(), Arc::downgrade(&slot));
        Role::Ask(slot)
    }
}

/// Sends each tree in `waiting` its part of the job's grant `all` (what is left is the asking
/// tree's), or the job's refusal. A tree that ended meanwhile drops its part, which releases it.
fn send(all: &mut Part, waiting: Vec<Added>) {
    for (charge, to) in waiting {
        // The grant holds every part added before it, so a part is always split off.
        let part = all
            .as_mut()
            .map(|granted| granted.split(&charge))
            .map_err(|refusal| *refusal)
            .transpose();
        let _sent = part.map(|part| to.send(part));
    }
}
