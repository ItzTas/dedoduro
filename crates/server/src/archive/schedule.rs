use super::{Archive, Pushed, RunError, causes};
use crate::storage::Storage;
use dedoduro_core::archive;
use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use sea_orm::DatabaseConnection;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

const SLOT_GRACE: Duration = Duration::from_secs(10 * 60);
const RETRY_PAUSE: Duration = Duration::from_secs(10 * 60);
const RETRIES: u8 = 3;
const LOOK_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Wait,
    Run(OffsetDateTime),
    Skip(OffsetDateTime),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Done,
    GoOnAfter(Duration),
    Failed,
}

impl From<&Result<Pushed, RunError>> for Outcome {
    fn from(result: &Result<Pushed, RunError>) -> Self {
        match result {
            Ok(Pushed {
                wait: Some(wait), ..
            }) => Self::GoOnAfter(*wait),
            Ok(_) => Self::Done,
            Err(_) => Self::Failed,
        }
    }
}

struct Slot<N> {
    next_time: N,
    due: OffsetDateTime,
    at: OffsetDateTime,
    retries: u8,
}

impl<N> Slot<N>
where
    N: Fn(OffsetDateTime) -> Result<OffsetDateTime, CoreError>,
{
    fn new(next_time: N, now: OffsetDateTime) -> Result<Self, CoreError> {
        let due = next_time(now)?;
        Ok(Self {
            next_time,
            due,
            at: due,
            retries: 0,
        })
    }

    fn next(&mut self, now: OffsetDateTime) -> Result<Step, CoreError> {
        if (self.next_time)(now)? < self.due {
            self.advance(now)?;
        }
        if now < self.at {
            return Ok(Step::Wait);
        }
        if now - self.at <= SLOT_GRACE {
            return Ok(Step::Run(self.due));
        }
        let missed = self.due;
        self.advance(now)?;
        Ok(Step::Skip(missed))
    }

    fn finished(&mut self, outcome: Outcome, now: OffsetDateTime) -> Result<(), CoreError> {
        match outcome {
            Outcome::GoOnAfter(wait) => self.at = now + wait,
            Outcome::Failed if self.retries < RETRIES => {
                self.retries += 1;
                self.at = now + RETRY_PAUSE;
            }
            Outcome::Done | Outcome::Failed => self.advance(now)?,
        }
        Ok(())
    }

    fn advance(&mut self, now: OffsetDateTime) -> Result<(), CoreError> {
        self.due = (self.next_time)(now)?;
        self.at = self.due;
        self.retries = 0;
        Ok(())
    }
}

pub fn spawn(
    archive: Arc<Archive>,
    database: DatabaseConnection,
    storage: Option<Storage>,
    clock: Clock,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        tokio::select! {
            () = stop.cancelled() => {}
            result = follow(&archive, &database, storage.as_ref(), &clock) => {
                if let Err(error) = result {
                    tracing::error!(error = %causes(&error, None), "cannot schedule the archive");
                }
            }
        }
    });
}

async fn follow(
    archive: &Archive,
    database: &DatabaseConnection,
    storage: Option<&Storage>,
    clock: &Clock,
) -> Result<(), CoreError> {
    if let Err(error) = archive::watch(database, clock()).await {
        tracing::error!(error = %causes(&error, None), "cannot start watching the archive");
    }
    let mut slot = Slot::new(|after| archive.next_time(after), clock())?;
    let mut looks = tokio::time::interval(LOOK_EVERY);
    looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        looks.tick().await;
        match slot.next(clock())? {
            Step::Wait => {}
            Step::Skip(missed) => tracing::warn!(%missed, "missed a time to archive the diary"),
            Step::Run(due) => {
                let result = archive.run(database, storage, due, clock).await;
                match &result {
                    Ok(pushed) => tracing::info!(?pushed, "archived the diary"),
                    Err(error) => {
                        tracing::error!(error = %causes(error, storage), "cannot archive the diary");
                    }
                }
                if let Err(error) = archive.record(database, &result, clock()).await {
                    tracing::warn!(error = %causes(&error, None), "cannot record the archive run");
                }
                slot.finished(Outcome::from(&result), clock())?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dedoduro_core::schedule::TimeZone;
    use time::macros::{datetime, time};

    const BEFORE: OffsetDateTime = datetime!(2026-12-15 02:00 UTC);
    const DUE: OffsetDateTime = datetime!(2026-12-15 03:00 UTC);
    const TOMORROW: OffsetDateTime = datetime!(2026-12-16 03:00 UTC);

    fn slot() -> Slot<impl Fn(OffsetDateTime) -> Result<OffsetDateTime, CoreError>> {
        Slot::new(
            |after| TimeZone::default().next_of(&[time!(03:00)], after),
            BEFORE,
        )
        .unwrap()
    }

    fn after(moment: OffsetDateTime, seconds: u64) -> OffsetDateTime {
        moment + Duration::from_secs(seconds)
    }

    #[test]
    fn slot_missed_by_more_than_the_grace_is_skipped() {
        let mut late = slot();
        let mut missed = slot();

        assert_eq!(late.next(after(DUE, 600)).unwrap(), Step::Run(DUE));
        assert_eq!(missed.next(after(DUE, 601)).unwrap(), Step::Skip(DUE));
        assert_eq!(missed.next(after(DUE, 602)).unwrap(), Step::Wait);
        assert_eq!(missed.next(TOMORROW).unwrap(), Step::Run(TOMORROW));
    }

    #[test]
    fn slot_retries_three_times_after_an_error() {
        let mut slot = slot();
        let mut now = DUE;
        for _ in 0..3 {
            assert_eq!(slot.next(now).unwrap(), Step::Run(DUE));
            slot.finished(Outcome::Failed, now).unwrap();
            assert_eq!(slot.next(after(now, 599)).unwrap(), Step::Wait);
            now = after(now, 600);
        }
        assert_eq!(slot.next(now).unwrap(), Step::Run(DUE));

        slot.finished(Outcome::Failed, now).unwrap();

        assert_eq!(slot.next(after(now, 600)).unwrap(), Step::Wait);
        assert_eq!(slot.next(TOMORROW).unwrap(), Step::Run(TOMORROW));
        slot.finished(Outcome::Failed, TOMORROW).unwrap();
        assert_eq!(
            slot.next(after(TOMORROW, 600)).unwrap(),
            Step::Run(TOMORROW)
        );
    }

    #[test]
    fn slot_goes_on_after_a_wait() {
        let mut slot = slot();

        slot.finished(Outcome::GoOnAfter(Duration::from_secs(3600)), DUE)
            .unwrap();

        assert_eq!(slot.next(after(DUE, 3599)).unwrap(), Step::Wait);
        assert_eq!(slot.next(after(DUE, 3600)).unwrap(), Step::Run(DUE));
        slot.finished(Outcome::Done, after(DUE, 3600)).unwrap();
        assert_eq!(slot.next(after(DUE, 3601)).unwrap(), Step::Wait);
        assert_eq!(slot.next(TOMORROW).unwrap(), Step::Run(TOMORROW));
    }

    #[test]
    fn clock_that_goes_back_brings_the_next_time_closer() {
        let mut slot = Slot::new(
            |after| TimeZone::default().next_of(&[time!(03:00)], after),
            datetime!(2027-03-01 12:00 UTC),
        )
        .unwrap();

        assert_eq!(slot.next(BEFORE).unwrap(), Step::Wait);

        assert_eq!(slot.next(DUE).unwrap(), Step::Run(DUE));
    }

    fn goes_back_while_pending(pending: Outcome) {
        const AHEAD: OffsetDateTime = datetime!(2027-03-02 03:00 UTC);
        let mut slot = Slot::new(
            |after| TimeZone::default().next_of(&[time!(03:00)], after),
            datetime!(2027-03-01 12:00 UTC),
        )
        .unwrap();
        assert_eq!(slot.next(AHEAD).unwrap(), Step::Run(AHEAD));
        slot.finished(Outcome::Failed, AHEAD).unwrap();
        slot.finished(pending, after(AHEAD, 600)).unwrap();

        assert_eq!(slot.next(BEFORE).unwrap(), Step::Wait);

        let mut now = DUE;
        for _ in 0..3 {
            assert_eq!(slot.next(now).unwrap(), Step::Run(DUE));
            slot.finished(Outcome::Failed, now).unwrap();
            now = after(now, 600);
        }
        assert_eq!(slot.next(now).unwrap(), Step::Run(DUE));
    }

    #[test]
    fn clock_that_goes_back_with_a_retry_pending_runs_at_the_next_time() {
        goes_back_while_pending(Outcome::Failed);
    }

    #[test]
    fn clock_that_goes_back_with_a_wait_pending_runs_at_the_next_time() {
        goes_back_while_pending(Outcome::GoOnAfter(Duration::from_secs(3600)));
    }

    #[test]
    fn clock_that_jumps_forward_does_not_run_at_once() {
        let mut slot = slot();
        let jumped = datetime!(2027-03-01 12:00 UTC);

        assert_eq!(slot.next(jumped).unwrap(), Step::Skip(DUE));

        assert_eq!(slot.next(jumped).unwrap(), Step::Wait);
        let next = datetime!(2027-03-02 03:00 UTC);
        assert_eq!(slot.next(next).unwrap(), Step::Run(next));
    }
}
