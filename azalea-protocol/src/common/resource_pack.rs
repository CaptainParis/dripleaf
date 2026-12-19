use azalea_buf::AzBuf;

/// What a client tells the server about a resource pack it was sent, in the
/// configuration and in the game state alike (vanilla's
/// `ServerboundResourcePackPacket.Action`).
///
/// For a pack it takes, a vanilla client sends [`Self::Accepted`], then
/// [`Self::Downloaded`], then [`Self::SuccessfullyLoaded`].
#[derive(AzBuf, Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourcePackAction {
    SuccessfullyLoaded = 0,
    Declined = 1,
    FailedDownload = 2,
    Accepted = 3,
    Downloaded = 4,
    InvalidUrl = 5,
    FailedReload = 6,
    Discarded = 7,
}

impl ResourcePackAction {
    /// Whether this is the last report about a pack. The server's
    /// configuration waits for one before it goes on.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Accepted | Self::Downloaded)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::AzBuf;

    use super::ResourcePackAction::{self, *};

    /// The ids of 1.21.4. `Downloaded` was missing, so each of the three
    /// actions after it was written with the id of the one before it, and a
    /// `Discarded` (7) that was read came out as the fallback for an unknown
    /// id, `SuccessfullyLoaded`.
    #[test]
    fn the_actions_have_vanillas_ids() {
        let in_order = [
            SuccessfullyLoaded,
            Declined,
            FailedDownload,
            Accepted,
            Downloaded,
            InvalidUrl,
            FailedReload,
            Discarded,
        ];
        for (id, action) in (0u8..).zip(in_order) {
            let mut written = Vec::new();
            action.azalea_write(&mut written).unwrap();
            assert_eq!(written, [id], "{action:?}");
            let read = ResourcePackAction::azalea_read(&mut Cursor::new(&[id][..]));
            assert_eq!(read.unwrap(), action);
        }
    }

    #[test]
    fn only_the_progress_reports_are_not_terminal() {
        assert!(!Accepted.is_terminal());
        assert!(!Downloaded.is_terminal());
        assert!(SuccessfullyLoaded.is_terminal());
        assert!(Declined.is_terminal());
        assert!(Discarded.is_terminal());
    }
}
