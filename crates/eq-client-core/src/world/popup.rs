//! The server's dialog as the world keeps it: the one open, and the serial
//! of the last one offered in this admission. [`Popup`] owns both.
use crate::popups::PopupOffer;

/// What the world keeps of the server's dialogs.
#[derive(Default)]
pub(super) struct Popup {
    /// The dialog received and not yet closed.
    open: Option<PopupOffer>,
    /// The serial of the last dialog offered in this admission.
    serial: u64,
}

impl Popup {
    /// The dialog received and not yet closed.
    pub(super) const fn open(&self) -> Option<&PopupOffer> {
        self.open.as_ref()
    }

    /// Whether an offer is newer than every one before it in this admission.
    pub(super) const fn is_new(&self, offer: &PopupOffer) -> bool {
        offer.serial > self.serial
    }

    /// A dialog was offered, and replaces any open one.
    pub(super) fn offer(&mut self, offer: &PopupOffer) {
        self.serial = offer.serial;
        self.open = Some(offer.clone());
    }

    /// The session closed the dialog with this serial, if it is the open one.
    pub(super) fn close(&mut self, serial: u64) {
        let _ = self.open.take_if(|offer| offer.serial == serial);
    }

    /// A reset withdraws the open dialog.
    pub(super) fn withdraw(&mut self) {
        self.open = None;
    }

    /// A new admission counts its dialogs from the start.
    pub(super) const fn forget_serial(&mut self) {
        self.serial = 0;
    }
}
