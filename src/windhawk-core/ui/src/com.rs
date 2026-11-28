//! A COM apartment scoped to the code that uses COM objects on the current
//! thread.

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::core::HRESULT;

/// `RPC_E_CHANGED_MODE`: `CoInitializeEx` rejecting STA because the thread is already
/// an MTA. COM is usable there as it is, so the guard proceeds without owning the
/// uninit.
const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106u32 as i32);

/// A COM apartment held while the thread uses COM objects. Entering initializes
/// the thread as STA (a modal picker needs it); `owned` tracks whether this
/// guard performed the init, so `Drop` balances it - a thread already in an MTA
/// (`RPC_E_CHANGED_MODE`) is used as-is and left untouched.
pub(crate) struct ComApartment {
    owned: bool,
}

impl ComApartment {
    pub(crate) fn enter() -> Option<ComApartment> {
        // SAFETY: CoInitializeEx is always safe to call; the guard balances a
        // successful one in `Drop`, on the same thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr.is_ok() {
            Some(ComApartment { owned: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Some(ComApartment { owned: false })
        } else {
            None
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balanced with the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}
