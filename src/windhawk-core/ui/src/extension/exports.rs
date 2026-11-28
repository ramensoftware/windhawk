//! The C entry points of the extension channel, as the parent module documents
//! them. build.rs has the linker export them from the executable by name.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use super::{Handler, REGISTRY};

pub type WhUiExtensionMessageHandler = Option<
    unsafe extern "C" fn(context: *mut c_void, extension: u64, message: *const u16, length: usize),
>;

/// The context a mod registered, handed back to its handler.
struct Context(*mut c_void);

// SAFETY: the pointer is never dereferenced here, only passed back to the mod's own
// handler, which the contract has run on a thread of the UI's.
unsafe impl Send for Context {}
// SAFETY: as above; handler calls are serialized, so it is never passed on twice at
// once.
unsafe impl Sync for Context {}

impl Context {
    // A method rather than a field read, so a closure captures the whole `Context`
    // and with it the impls above.
    fn get(&self) -> *mut c_void {
        self.0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WhUiExtensionRegister(
    script: *const u16,
    handler: WhUiExtensionMessageHandler,
    context: *mut c_void,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: per the contract, `script` is null or a NUL-terminated string.
        let Some(script) = (unsafe { read_terminated(script) }) else {
            return 0;
        };
        let handler = handler.map(|handler| {
            let context = Context(context);
            Box::new(move |extension: u64, message: &str| {
                let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
                // SAFETY: the mod keeps `handler` and `context` valid until
                // unregistering returns, which waits out this call; `text` holds
                // `text.len() - 1` units and the NUL, and outlives the call.
                unsafe { handler(context.get(), extension, text.as_ptr(), text.len() - 1) }
            }) as Handler
        });
        REGISTRY.register(script, handler)
    }))
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn WhUiExtensionPostMessage(
    extension: u64,
    message: *const u16,
    length: usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let units = match length {
            0 => &[][..],
            _ if message.is_null() => return false,
            // SAFETY: per the contract, `message` points to `length` readable units.
            _ => unsafe { std::slice::from_raw_parts(message, length) },
        };
        REGISTRY.post(extension, &String::from_utf16_lossy(units))
    }))
    .unwrap_or(false)
    .into()
}

#[unsafe(no_mangle)]
pub extern "C" fn WhUiExtensionUnregister(extension: u64) {
    // A handler call the exit ended midway never returns, so waiting it out would
    // hold the exit forever.
    if process_exiting() {
        return;
    }
    let _ = catch_unwind(|| REGISTRY.unregister(extension));
}

/// Whether the process is exiting: `ExitProcess` has ended every other thread
/// and is notifying the loaded modules.
fn process_exiting() -> bool {
    // SAFETY: the export takes nothing and only reads loader state.
    rtl_dll_shutdown_in_progress()
        .is_some_and(|shutdown_in_progress| unsafe { shutdown_in_progress() != 0 })
}

/// ntdll's undocumented `RtlDllShutdownInProgress`, resolved at run time so that
/// an ntdll without it reads as a process that is not exiting.
fn rtl_dll_shutdown_in_progress() -> Option<unsafe extern "system" fn() -> u8> {
    // SAFETY: the module name is a NUL-terminated wide literal; ntdll is loaded
    // in every process, and a null handle is checked below.
    let ntdll = unsafe { GetModuleHandleW(windows_sys::w!("ntdll.dll")) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: `ntdll` is a module handle and the export name a NUL-terminated C
    // string.
    let export = unsafe { GetProcAddress(ntdll, c"RtlDllShutdownInProgress".as_ptr().cast()) }?;
    // SAFETY: the export takes no arguments and returns a BOOLEAN.
    Some(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn() -> u8>(
            export,
        )
    })
}

/// The string at `text`, with unpaired surrogates replaced, or `None` for null.
///
/// # Safety
/// `text` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn read_terminated(text: *const u16) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let mut length = 0;
    // SAFETY: every unit up to and including the NUL is readable.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the `length` units before the NUL were just read.
    let units = unsafe { std::slice::from_raw_parts(text, length) };
    Some(String::from_utf16_lossy(units))
}

#[cfg(test)]
mod tests {
    use super::super::{close_script, deliver_script, run_script};
    use super::*;
    use std::sync::{Mutex, mpsc};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn a_terminated_string_is_read_up_to_its_nul() {
        // SAFETY: each argument is null or NUL-terminated.
        unsafe {
            assert_eq!(read_terminated(std::ptr::null()), None);
            assert_eq!(read_terminated(wide("").as_ptr()).as_deref(), Some(""));
            assert_eq!(
                read_terminated(wide("a\u{1F600}b").as_ptr()).as_deref(),
                Some("a\u{1F600}b")
            );
            assert_eq!(
                read_terminated([0xD800, 0x61, 0].as_ptr()).as_deref(),
                Some("\u{fffd}a")
            );
        }
    }

    // What the handler records, keyed by the context it was registered with.
    unsafe extern "C" fn record(
        context: *mut c_void,
        extension: u64,
        message: *const u16,
        length: usize,
    ) {
        // SAFETY: the tests register a live `Mutex<Vec<(u64, Vec<u16>)>>` as the
        // context, and the message holds `length` units and a NUL.
        unsafe {
            let received = &*(context as *const Mutex<Vec<(u64, Vec<u16>)>>);
            let units = std::slice::from_raw_parts(message, length + 1);
            received.lock().unwrap().push((extension, units.to_vec()));
        }
    }

    #[test]
    fn the_handler_gets_its_context_its_id_and_the_message_with_its_length_and_nul() {
        let received = Mutex::new(Vec::<(u64, Vec<u16>)>::new());
        let script = wide("");
        // SAFETY: the script is NUL-terminated and `received` outlives the
        // registration, which ends below.
        let id = unsafe {
            WhUiExtensionRegister(
                script.as_ptr(),
                Some(record),
                &raw const received as *mut c_void,
            )
        };
        assert_ne!(id, 0);

        REGISTRY.receive(id, "x\0\u{1F600}");
        WhUiExtensionUnregister(id);
        REGISTRY.receive(id, "late");

        assert_eq!(*received.lock().unwrap(), [(id, wide("x\0\u{1F600}"))]);
    }

    #[test]
    fn the_process_reads_as_exiting_only_once_it_is() {
        assert!(rtl_dll_shutdown_in_progress().is_some());
        assert!(!process_exiting());
    }

    #[test]
    fn registering_without_a_script_fails() {
        // SAFETY: a null script is part of the contract.
        let id = unsafe { WhUiExtensionRegister(std::ptr::null(), None, std::ptr::null_mut()) };
        assert_eq!(id, 0);
    }

    #[test]
    fn a_post_hands_the_page_the_units_it_was_given() {
        let (page, scripts) = mpsc::channel();
        REGISTRY.connect(page);
        REGISTRY.attach();
        let script = wide("");
        let message = [0x61, 0xD800, 0x62];
        // SAFETY: the script is NUL-terminated, and each message holds `length` units.
        let (id, posted) = unsafe {
            let id = WhUiExtensionRegister(script.as_ptr(), None, std::ptr::null_mut());
            let posted = [
                WhUiExtensionPostMessage(id, message.as_ptr(), 2),
                WhUiExtensionPostMessage(id, std::ptr::null(), 0),
                WhUiExtensionPostMessage(id, std::ptr::null(), 1),
                WhUiExtensionPostMessage(0, message.as_ptr(), 1),
            ];
            (id, posted)
        };
        WhUiExtensionUnregister(id);
        WhUiExtensionUnregister(0);

        assert_eq!(posted, [1, 1, 0, 0]);
        // Other tests share the registry, so only this extension's scripts count.
        let sent: Vec<String> = scripts
            .try_iter()
            .filter_map(|(extension, script)| (extension == id).then_some(script))
            .collect();
        assert_eq!(
            sent,
            [
                run_script(id, ""),
                deliver_script(id, "a\u{fffd}"),
                deliver_script(id, ""),
                close_script(id),
            ]
        );
    }
}
