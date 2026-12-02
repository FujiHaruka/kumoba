mod limits;

use crate::{Error, Result};
use limits::{Limits, Short};
pub(crate) use limits::{Need, Usage};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::{sync::oneshot, time::Instant};

struct Waiter {
    id: u64,
    need: Need,
    grant: oneshot::Sender<Slot>,
}

#[derive(Default)]
struct Ledger {
    usage: Usage,
    next_id: u64,
    queue: VecDeque<Waiter>,
}

pub(crate) struct Admission {
    limits: Limits,
    ledger: Mutex<Ledger>,
}

pub(crate) struct Slot {
    admission: Arc<Admission>,
    need: Need,
}

impl Slot {
    pub fn need(&self) -> Need {
        self.need
    }

    pub fn belongs_to(&self, admission: &Arc<Admission>) -> bool {
        Arc::ptr_eq(&self.admission, admission)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.admission.release(self.need);
    }
}

struct Queued {
    admission: Arc<Admission>,
    id: u64,
    receiver: oneshot::Receiver<Slot>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        let undelivered = {
            let mut ledger = self.admission.ledger();
            ledger.queue.retain(|waiter| waiter.id != self.id);
            self.admission.grant(&mut ledger)
        };
        drop(undelivered);
    }
}

impl Admission {
    pub fn new(max_running: usize, macos_max: usize, budget_mib: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            limits: Limits {
                max_running,
                macos_max,
                budget_mib,
            },
            ledger: Mutex::default(),
        })
    }

    pub fn budget_mib(&self) -> Option<u64> {
        self.limits.budget_mib
    }

    pub fn usage(&self) -> Usage {
        self.ledger().usage
    }

    pub fn check(&self, memory_mib: u64) -> Result<()> {
        match self.limits.budget_mib {
            Some(budget_mib) if memory_mib > budget_mib => Err(Error::ExceedsHostMemory {
                memory_mib,
                budget_mib,
            }),
            _ => Ok(()),
        }
    }

    pub fn try_admit(self: &Arc<Self>, need: Need) -> Result<Slot> {
        self.check(need.memory_mib)?;
        let mut ledger = self.ledger();
        self.take(&mut ledger, need).ok_or(Error::Capacity)
    }

    pub async fn admit(self: &Arc<Self>, need: Need, deadline: Instant) -> Result<Slot> {
        self.check(need.memory_mib)?;
        let mut queued = {
            let mut ledger = self.ledger();
            if let Some(slot) = self.take(&mut ledger, need) {
                return Ok(slot);
            }
            if deadline <= Instant::now() {
                return Err(Error::Capacity);
            }
            let id = ledger.next_id;
            ledger.next_id += 1;
            let (grant, receiver) = oneshot::channel();
            ledger.queue.push_back(Waiter { id, need, grant });
            Queued {
                admission: self.clone(),
                id,
                receiver,
            }
        };
        match tokio::time::timeout_at(deadline, &mut queued.receiver).await {
            Ok(Ok(slot)) => Ok(slot),
            _ => Err(Error::Capacity),
        }
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(self: &Arc<Self>, ledger: &mut Ledger, need: Need) -> Option<Slot> {
        let mut blocked = Short::default();
        for waiter in &ledger.queue {
            blocked.add(limits::short(self.limits, ledger.usage, waiter.need));
        }
        ledger.usage = limits::admit(self.limits, ledger.usage, blocked, need)?;
        Some(Slot {
            admission: self.clone(),
            need,
        })
    }

    fn grant(self: &Arc<Self>, ledger: &mut Ledger) -> Vec<Slot> {
        let mut blocked = Short::default();
        let mut undelivered = Vec::new();
        let mut index = 0;
        while index < ledger.queue.len() {
            let need = ledger.queue[index].need;
            let Some(usage) = limits::admit(self.limits, ledger.usage, blocked, need) else {
                blocked.add(limits::short(self.limits, ledger.usage, need));
                index += 1;
                continue;
            };
            let Some(waiter) = ledger.queue.remove(index) else {
                break;
            };
            ledger.usage = usage;
            let slot = Slot {
                admission: self.clone(),
                need,
            };
            if let Err(slot) = waiter.grant.send(slot) {
                undelivered.push(slot);
            }
        }
        undelivered
    }

    fn release(self: &Arc<Self>, need: Need) {
        let undelivered = {
            let mut ledger = self.ledger();
            ledger.usage.running -= 1;
            ledger.usage.memory_mib -= need.memory_mib;
            if need.macos {
                ledger.usage.macos -= 1;
            }
            self.grant(&mut ledger)
        };
        drop(undelivered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn linux(memory_mib: u64) -> Need {
        Need {
            memory_mib,
            macos: false,
        }
    }

    fn macos(memory_mib: u64) -> Need {
        Need {
            memory_mib,
            macos: true,
        }
    }

    fn later(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn without_a_budget_only_the_count_binds() {
        let admission = Admission::new(2, 2, None);
        let first = admission.try_admit(linux(16384)).unwrap();
        let _second = admission.try_admit(linux(16384)).unwrap();
        assert!(matches!(
            admission.try_admit(linux(256)),
            Err(Error::Capacity)
        ));
        assert_eq!(admission.usage().memory_mib, 32768);
        drop(first);
        assert_eq!(
            admission.usage(),
            Usage {
                running: 1,
                macos: 0,
                memory_mib: 16384
            }
        );
    }

    #[test]
    fn the_budget_admits_sandboxes_of_any_size_until_it_is_spent() {
        let admission = Admission::new(8, 2, Some(14336));
        let held: Vec<_> = [4096, 4096, 6144]
            .into_iter()
            .map(|mib| admission.try_admit(linux(mib)).unwrap())
            .collect();
        assert_eq!(admission.usage().memory_mib, 14336);
        assert!(matches!(
            admission.try_admit(linux(4096)),
            Err(Error::Capacity)
        ));
        assert!(matches!(
            admission.try_admit(linux(256)),
            Err(Error::Capacity)
        ));
        drop(held);
        assert_eq!(admission.usage().memory_mib, 0);
        let small: Vec<_> = (0..8)
            .map(|_| admission.try_admit(linux(256)).unwrap())
            .collect();
        assert!(matches!(
            admission.try_admit(linux(256)),
            Err(Error::Capacity)
        ));
        drop(small);
    }

    #[test]
    fn a_sandbox_larger_than_the_whole_budget_is_refused_for_good() {
        let admission = Admission::new(8, 2, Some(14336));
        assert!(matches!(
            admission.try_admit(linux(16384)),
            Err(Error::ExceedsHostMemory {
                memory_mib: 16384,
                budget_mib: 14336
            })
        ));
        assert!(admission.try_admit(linux(14336)).is_ok());
        assert_eq!(admission.usage().running, 0);
    }

    #[tokio::test]
    async fn a_large_waiter_is_not_overtaken_by_smaller_requests() {
        let admission = Admission::new(8, 2, Some(8192));
        let first = admission.try_admit(linux(4096)).unwrap();
        let _second = admission.try_admit(linux(2048)).unwrap();
        let large = {
            let admission = admission.clone();
            tokio::spawn(async move { admission.admit(linux(6144), later(10_000)).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(
            admission.try_admit(linux(1024)),
            Err(Error::Capacity)
        ));
        let small = {
            let admission = admission.clone();
            tokio::spawn(async move { admission.admit(linux(1024), later(10_000)).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!small.is_finished());
        drop(first);
        let large = large.await.unwrap().unwrap();
        assert_eq!(admission.usage().memory_mib, 8192);
        assert!(!small.is_finished());
        drop(large);
        let small = small.await.unwrap().unwrap();
        assert_eq!(admission.usage().memory_mib, 3072);
        drop(small);
    }

    #[tokio::test]
    async fn a_waiter_that_gives_up_lets_the_ones_behind_it_in() {
        let admission = Admission::new(8, 2, Some(8192));
        let _held = admission.try_admit(linux(4096)).unwrap();
        let timed_out = admission.admit(linux(6144), later(50));
        let small = {
            let admission = admission.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                admission.admit(linux(2048), later(10_000)).await
            })
        };
        assert!(matches!(timed_out.await, Err(Error::Capacity)));
        let small = tokio::time::timeout(Duration::from_secs(5), small)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(admission.usage().memory_mib, 6144);
        drop(small);

        let cancelled = {
            let admission = admission.clone();
            tokio::spawn(async move { admission.admit(linux(6144), later(10_000)).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(
            admission.try_admit(linux(2048)),
            Err(Error::Capacity)
        ));
        cancelled.abort();
        let _ = cancelled.await;
        assert!(admission.try_admit(linux(2048)).is_ok());
        assert_eq!(admission.usage().memory_mib, 4096);
    }

    #[tokio::test]
    async fn the_count_still_binds_with_memory_to_spare() {
        let admission = Admission::new(2, 2, Some(65536));
        let _held: Vec<_> = (0..2)
            .map(|_| admission.try_admit(linux(256)).unwrap())
            .collect();
        assert!(matches!(
            admission.admit(linux(256), later(20)).await,
            Err(Error::Capacity)
        ));
        assert_eq!(admission.usage().running, 2);
    }

    #[tokio::test]
    async fn a_macos_waiter_short_only_of_its_own_slot_does_not_hold_up_linux() {
        let admission = Admission::new(8, 2, Some(32768));
        let held: Vec<_> = (0..2)
            .map(|_| admission.try_admit(macos(4096)).unwrap())
            .collect();
        let waiter = {
            let admission = admission.clone();
            tokio::spawn(async move { admission.admit(macos(4096), later(10_000)).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let other = admission.try_admit(linux(4096)).unwrap();
        assert!(matches!(
            admission.try_admit(macos(4096)),
            Err(Error::Capacity)
        ));
        drop(held);
        let granted = waiter.await.unwrap().unwrap();
        assert_eq!(
            admission.usage(),
            Usage {
                running: 2,
                macos: 1,
                memory_mib: 8192
            }
        );
        drop((other, granted));
        assert_eq!(admission.usage().memory_mib, 0);
    }

    #[tokio::test]
    async fn a_request_with_no_wait_never_joins_the_queue() {
        let admission = Admission::new(8, 2, Some(8192));
        let _held = admission.try_admit(linux(6144)).unwrap();
        assert!(matches!(
            admission.admit(linux(4096), Instant::now()).await,
            Err(Error::Capacity)
        ));
        let ledger = admission.ledger();
        assert!(ledger.queue.is_empty());
        assert_eq!(ledger.next_id, 0);
    }

    #[tokio::test]
    async fn a_grant_to_a_waiter_that_left_comes_back() {
        let admission = Admission::new(1, 2, None);
        let held = admission.try_admit(linux(512)).unwrap();
        let mut waiting = Box::pin(admission.admit(linux(512), later(10_000)));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut waiting)
                .await
                .is_err()
        );
        drop(held);
        drop(waiting);
        assert_eq!(admission.usage().running, 0);
        assert!(admission.try_admit(linux(512)).is_ok());
    }
}
