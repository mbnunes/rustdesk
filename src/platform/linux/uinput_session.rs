//! FreeBSD has no logind seat to watch and no uinput service, so the seat stays
//! `Unavailable`: `start_os_service` then never restarts for input recovery and
//! never holds back the root `--server`, as before the Linux seat tracking.
use hbb_common::tokio::sync::watch;

pub(crate) enum Seat {
    Unavailable,
}

impl Seat {
    pub(crate) fn session_id(&self) -> Option<&str> {
        None
    }
}

pub(crate) type SessionChanges = watch::Receiver<Seat>;

#[derive(Default)]
pub(crate) struct FallbackSeat;

impl FallbackSeat {
    pub(crate) fn observe(&self, _sid: &str) {}
}

pub(crate) fn watch_seat() -> (FallbackSeat, SessionChanges) {
    let (_, changes) = watch::channel(Seat::Unavailable);
    (FallbackSeat, changes)
}
