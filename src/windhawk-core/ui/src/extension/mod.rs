//! Extensions: scripts that mods loaded into `windhawk-ui.exe` run in the main
//! window, each with a message channel back to the mod that registered it.
//!
//! The executable exports the entry points ([`exports`]). A mod looks them up with
//! `GetProcAddress(GetModuleHandleW(NULL), ...)`, which finds none in an older
//! Windhawk, and may call them from any thread, `Wh_ModInit` included:
//!
//! ```c
//! typedef void (*WhUiExtensionMessageHandler)(void* context, UINT64 extension,
//!                                             const wchar_t* message, size_t length);
//! UINT64 WhUiExtensionRegister(const wchar_t* script,
//!                              WhUiExtensionMessageHandler handler, void* context);
//! BOOL WhUiExtensionPostMessage(UINT64 extension, const wchar_t* message, size_t length);
//! void WhUiExtensionUnregister(UINT64 extension);
//! ```
//!
//! - `WhUiExtensionRegister` returns the extension's id, or 0 for a null `script`.
//!   The script runs in every document the window loads, once that document has
//!   been parsed (`DOMContentLoaded`), and in the current one at once if it has
//!   been. Either way the front-end may already be on screen. It runs as the body
//!   of a function, so its declarations stay its own, with its port in scope as
//!   `windhawkExtension`. If it does not compile, or throws before it returns, the
//!   log pane says so (`[WH] windhawk-ui extension <id>: ...`); one that threw
//!   keeps its port.
//! - `handler`, which may be null, receives each message the script posts, in
//!   order, on a thread of the UI's own: `length` UTF-16 units, NUL-terminated, valid
//!   for the call, with the extension's id. The first can arrive before
//!   `WhUiExtensionRegister` has returned, so a reply uses the id the handler was
//!   given, as does work the handler hands to another thread. Calls to every
//!   extension's handler share that thread, so one that blocks delays them all.
//! - `WhUiExtensionPostMessage` hands `length` UTF-16 units to the script as a
//!   `message` event. It fails for an unknown id and before the first document has
//!   been parsed, which a script that speaks first never sees. Success means only
//!   that the page has the message: a script that did not compile never sees it,
//!   and a message posted while the window loads another document, as on a reload,
//!   is lost before the script runs there. A script that speaks first tells its
//!   mod when it runs again.
//! - `WhUiExtensionUnregister` closes the port, which raises `close` in the page
//!   and drops anything posted to it after that. It returns once no call to the
//!   handler is running (unless it is called from one), so a mod calls it before
//!   unloading and may then free `context`. Called while the process exits, from
//!   a global destructor or `DLL_PROCESS_DETACH`, it returns at once: no other
//!   thread is left to run a handler.
//!
//! The port is an `EventTarget` with `postMessage(string)`, `message` events whose
//! `data` is the string, a `close` event, and `onmessage`/`onclose`. Messages that
//! arrive before the script listens for them wait for its first `message` listener.
//! Unpaired surrogates in either direction become U+FFFD.
//!
//! The page's content security policy (`tauri.conf.json`) does not govern a
//! script's own source, but it does govern what the script does: it can load only
//! what the page may (`connect-src` for `fetch`, `img-src` for images, and so on),
//! and it cannot `eval`.
//!
//! The page's own scripts can reach every channel through the commands below, as
//! they can every other command the shell serves. The elevated helper is
//! `windhawk-ui.exe` too, with no window, so an extension registered there never
//! runs.

mod exports;
mod page;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use tauri::{AppHandle, Manager};

/// What an extension's mod does with a message its script posted, given the
/// extension's id.
type Handler = Box<dyn Fn(u64, &str) + Send + Sync>;

/// The extensions of this process.
static REGISTRY: Registry = Registry::new();

/// The page global the bridge script defines.
const BRIDGE: &str = "window.__windhawkExtensions";

thread_local! {
    /// The extension whose handler this thread is running.
    static IN_HANDLER: Cell<Option<u64>> = const { Cell::new(None) };
}

struct Registry {
    state: Mutex<State>,
    /// Signalled when a call to a handler returns.
    call_ended: Condvar,
}

struct State {
    next_id: u64,
    extensions: BTreeMap<u64, Arc<Extension>>,
    /// The extensions whose handler is running, registered or not.
    calling: BTreeSet<u64>,
    /// Where scripts for the page go, once there is a window, each with the
    /// extension it is for.
    page: Option<Sender<(u64, String)>>,
    /// Whether a document has been parsed and asked for the extensions.
    attached: bool,
}

struct Extension {
    script: String,
    handler: Option<Handler>,
}

/// A call to extension `id`'s handler on this thread, which ends when this drops.
struct Call<'a> {
    registry: &'a Registry,
    id: u64,
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        IN_HANDLER.set(None);
        self.registry.lock().calling.remove(&self.id);
        self.registry.call_ended.notify_all();
    }
}

impl State {
    /// Queue extension `id`'s `script` for the page; whether there was a page to
    /// queue it for.
    fn send(&self, id: u64, script: String) -> bool {
        self.page
            .as_ref()
            .is_some_and(|page| page.send((id, script)).is_ok())
    }
}

impl Registry {
    const fn new() -> Self {
        Registry {
            state: Mutex::new(State {
                next_id: 0,
                extensions: BTreeMap::new(),
                calling: BTreeSet::new(),
                page: None,
                attached: false,
            }),
            call_ended: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `state` once no call to extension `id`'s handler is running.
    fn wait_out<'a>(&self, state: MutexGuard<'a, State>, id: u64) -> MutexGuard<'a, State> {
        self.call_ended
            .wait_while(state, |state| state.calling.contains(&id))
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, script: String, handler: Option<Handler>) -> u64 {
        let mut state = self.lock();
        state.next_id += 1;
        let id = state.next_id;
        if state.attached {
            state.send(id, run_script(id, &script));
        }
        let extension = Extension { script, handler };
        state.extensions.insert(id, Arc::new(extension));
        id
    }

    fn post(&self, id: u64, message: &str) -> bool {
        let state = self.lock();
        state.attached
            && state.extensions.contains_key(&id)
            && state.send(id, deliver_script(id, message))
    }

    fn unregister(&self, id: u64) {
        let mut state = self.lock();
        if state.extensions.remove(&id).is_some() && state.attached {
            state.send(id, close_script(id));
        }
        // Its own handler unregistering is the call there would be to wait for.
        // Any other waits, even one that finds the extension already removed.
        if IN_HANDLER.get() != Some(id) {
            drop(self.wait_out(state, id));
        }
    }

    /// A document has been parsed: run every extension in it, in the order they
    /// registered.
    fn attach(&self) {
        let mut state = self.lock();
        state.attached = true;
        for (id, extension) in &state.extensions {
            state.send(*id, run_script(*id, &extension.script));
        }
    }

    fn connect(&self, page: Sender<(u64, String)>) {
        self.lock().page = Some(page);
    }

    /// Hand `message` from extension `id`'s script to its handler, if it is still
    /// registered.
    fn receive(&self, id: u64, message: &str) {
        // Calls to one handler do not overlap.
        let mut state = self.wait_out(self.lock(), id);
        let Some(extension) = state.extensions.get(&id).cloned() else {
            return;
        };
        let Some(handler) = &extension.handler else {
            return;
        };
        state.calling.insert(id);
        drop(state);
        let _call = Call { registry: self, id };
        IN_HANDLER.set(Some(id));
        handler(id, message);
    }
}

/// The page script that runs extension `id`.
///
/// The source goes on lines of its own, so a trailing line comment cannot swallow
/// the close of the function around it.
fn run_script(id: u64, script: &str) -> String {
    format!("{BRIDGE}&&{BRIDGE}.run({id},function(windhawkExtension){{\n{script}\n}});")
}

fn deliver_script(id: u64, message: &str) -> String {
    format!("{BRIDGE}&&{BRIDGE}.deliver({id},{});", js_string(message))
}

fn close_script(id: u64) -> String {
    format!("{BRIDGE}&&{BRIDGE}.close({id});")
}

/// `text` as a JavaScript string literal.
fn js_string(text: &str) -> String {
    // Unreachable for a string; an empty literal delivers an empty message.
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

/// The page half of the channel, injected into every document the main window loads.
pub fn bridge_init_script() -> &'static str {
    include_str!("bridge.js")
}

/// The handler thread's queue, which [`wh_extension_post`] feeds.
pub struct Inbox(Sender<(u64, String)>);

/// Connect the extensions to the app's main window.
///
/// Scripts reach the page from a thread of their own, never from the event loop's:
/// Tauri runs a call on the webview made from that thread at once and one made from
/// any other later, so mixing the two would reorder what the page is told.
pub fn start(app: &AppHandle) {
    let (to_handlers, messages) = mpsc::channel::<(u64, String)>();
    let handlers = std::thread::Builder::new()
        .name("wh-extension-handlers".to_owned())
        .spawn(move || {
            for (id, message) in messages {
                let _ = catch_unwind(AssertUnwindSafe(|| REGISTRY.receive(id, &message)));
            }
        });
    if let Err(error) = handlers {
        eprintln!("windhawk-ui: extension messages will not be delivered: {error}");
    }
    app.manage(Inbox(to_handlers));

    let (to_page, scripts) = mpsc::channel::<(u64, String)>();
    let window_app = app.clone();
    let page = std::thread::Builder::new()
        .name("wh-extension-page".to_owned())
        .spawn(move || {
            for (id, script) in scripts {
                if let Some(window) = window_app.get_webview_window("main") {
                    page::evaluate(&window, id, script);
                }
            }
        });
    match page {
        Ok(_) => REGISTRY.connect(to_page),
        Err(error) => eprintln!("windhawk-ui: extensions will not run: {error}"),
    }
}

/// A document has been parsed and asks for the extensions. An app command, not
/// ACL-gated.
#[tauri::command]
pub fn wh_extension_attach() {
    REGISTRY.attach();
}

/// What the page's scripts posted, as `[extension, message]` pairs in posting
/// order. An app command, not ACL-gated; it only queues, since it runs on the
/// thread that serves the webview.
#[tauri::command]
pub fn wh_extension_post(messages: Vec<(u64, String)>, inbox: tauri::State<'_, Inbox>) {
    for message in messages {
        let _ = inbox.0.send(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::time::Duration;

    fn connected() -> (Registry, Receiver<(u64, String)>) {
        let registry = Registry::new();
        let (page, scripts) = mpsc::channel();
        registry.connect(page);
        (registry, scripts)
    }

    fn sent(scripts: &Receiver<(u64, String)>) -> Vec<(u64, String)> {
        scripts.try_iter().collect()
    }

    fn recorder() -> (Handler, Receiver<(u64, String)>) {
        let (tx, rx) = mpsc::channel();
        let handler: Handler = Box::new(move |id, message| {
            let _ = tx.send((id, message.to_owned()));
        });
        (handler, rx)
    }

    /// A handler that reports each call starting, then runs until released.
    fn blocking() -> (Handler, Receiver<()>, Sender<()>) {
        let (entered, handler_entered) = mpsc::channel();
        let (release, handler_released) = mpsc::channel::<()>();
        let handler_released = Mutex::new(handler_released);
        let handler: Handler = Box::new(move |_, _| {
            entered.send(()).unwrap();
            let _ = handler_released.lock().unwrap().recv();
        });
        (handler, handler_entered, release)
    }

    /// Unregister `id` from two threads at once, one of which finds it already
    /// removed, and assert that neither returns before `release` lets the running
    /// handler return.
    fn assert_unregistering_waits(registry: &Arc<Registry>, id: u64, release: Sender<()>) {
        let (done, unregistered) = mpsc::channel();
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (unregistering, done) = (Arc::clone(registry), done.clone());
                std::thread::spawn(move || {
                    unregistering.unregister(id);
                    done.send(()).unwrap();
                })
            })
            .collect();
        assert_eq!(
            unregistered.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        );

        release.send(()).unwrap();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(unregistered.try_iter().count(), 2);
    }

    #[test]
    fn a_script_waits_for_a_document_to_be_parsed() {
        let (registry, scripts) = connected();
        let id = registry.register("first();".to_owned(), None);
        assert!(sent(&scripts).is_empty());

        registry.attach();
        assert_eq!(sent(&scripts), [(id, run_script(id, "first();"))]);
    }

    #[test]
    fn a_script_registered_into_a_parsed_document_runs_at_once() {
        let (registry, scripts) = connected();
        registry.attach();

        let id = registry.register("late();".to_owned(), None);
        assert_eq!(sent(&scripts), [(id, run_script(id, "late();"))]);
    }

    // A reload is a new document, and every extension still registered runs in it.
    #[test]
    fn each_document_runs_the_scripts_registered_at_the_time() {
        let (registry, scripts) = connected();
        let kept = registry.register("kept();".to_owned(), None);
        let gone = registry.register("gone();".to_owned(), None);
        registry.attach();
        registry.unregister(gone);
        let _ = sent(&scripts);

        registry.attach();
        assert_eq!(sent(&scripts), [(kept, run_script(kept, "kept();"))]);
    }

    #[test]
    fn a_message_reaches_the_page_only_once_a_document_has_been_parsed() {
        let (registry, scripts) = connected();
        let id = registry.register(String::new(), None);
        assert!(!registry.post(id, "early"));

        registry.attach();
        let _ = sent(&scripts);
        assert!(registry.post(id, "hello"));
        assert!(!registry.post(id + 1, "nobody"));
        assert_eq!(sent(&scripts), [(id, deliver_script(id, "hello"))]);
    }

    #[test]
    fn nothing_reaches_a_page_that_is_not_there() {
        let registry = Registry::new();
        let id = registry.register(String::new(), None);
        registry.attach();
        assert!(!registry.post(id, "hello"));
    }

    #[test]
    fn unregistering_closes_the_port_and_ends_the_conversation() {
        let (registry, scripts) = connected();
        let (handler, received) = recorder();
        let id = registry.register(String::new(), Some(handler));
        registry.attach();
        let _ = sent(&scripts);

        registry.unregister(id);
        assert_eq!(sent(&scripts), [(id, close_script(id))]);
        assert!(!registry.post(id, "late"));
        registry.receive(id, "late");
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn each_message_reaches_the_handler_of_its_extension() {
        let registry = Registry::new();
        let (first, first_received) = recorder();
        let (second, second_received) = recorder();
        let first_id = registry.register(String::new(), Some(first));
        let second_id = registry.register(String::new(), Some(second));
        let silent = registry.register(String::new(), None);

        registry.receive(second_id, "b");
        registry.receive(first_id, "a");
        registry.receive(silent, "nobody listens");

        assert_eq!(
            first_received.try_iter().collect::<Vec<_>>(),
            [(first_id, "a".to_owned())]
        );
        assert_eq!(
            second_received.try_iter().collect::<Vec<_>>(),
            [(second_id, "b".to_owned())]
        );
    }

    // The mod frees its handler's context once unregistering returns, so it must
    // not return while the handler is still running.
    #[test]
    fn unregistering_waits_for_a_running_handler() {
        let registry = Arc::new(Registry::new());
        let (handler, handler_entered, release) = blocking();
        let id = registry.register(String::new(), Some(handler));

        let receiving = Arc::clone(&registry);
        let handler_thread = std::thread::spawn(move || receiving.receive(id, "busy"));
        handler_entered.recv().unwrap();

        assert_unregistering_waits(&registry, id, release);
        handler_thread.join().unwrap();
    }

    #[test]
    fn unregistering_waits_for_a_handler_that_unregistered_itself() {
        let registry = Arc::new(Registry::new());
        let handler_registry = Arc::clone(&registry);
        let (blocking_handler, handler_entered, release) = blocking();
        let id = registry.register(
            String::new(),
            Some(Box::new(move |id, message| {
                handler_registry.unregister(id);
                blocking_handler(id, message);
            })),
        );

        let receiving = Arc::clone(&registry);
        let handler_thread = std::thread::spawn(move || receiving.receive(id, "goodbye"));
        handler_entered.recv().unwrap();
        assert!(!registry.lock().extensions.contains_key(&id));

        assert_unregistering_waits(&registry, id, release);
        handler_thread.join().unwrap();
    }

    // Mods unload one after another, so one mod's busy handler must not hold up
    // the next mod's unloading.
    #[test]
    fn unregistering_does_not_wait_for_another_extensions_handler() {
        let registry = Arc::new(Registry::new());
        let (handler, handler_entered, release) = blocking();
        let busy = registry.register(String::new(), Some(handler));
        let (other_handler, _) = recorder();
        let other = registry.register(String::new(), Some(other_handler));

        let receiving = Arc::clone(&registry);
        let handler_thread = std::thread::spawn(move || receiving.receive(busy, "busy"));
        handler_entered.recv().unwrap();

        let (done, unregistered) = mpsc::channel();
        let unregistering = Arc::clone(&registry);
        let unregister_thread = std::thread::spawn(move || {
            unregistering.unregister(other);
            done.send(()).unwrap();
        });
        assert_eq!(unregistered.recv_timeout(Duration::from_secs(10)), Ok(()));

        release.send(()).unwrap();
        handler_thread.join().unwrap();
        unregister_thread.join().unwrap();
    }

    #[test]
    fn a_handler_may_unregister_its_own_extension() {
        let registry = Arc::new(Registry::new());
        let handler_registry = Arc::clone(&registry);
        let id = registry.register(
            String::new(),
            Some(Box::new(move |id, _| handler_registry.unregister(id))),
        );

        registry.receive(id, "goodbye");
        assert!(!registry.lock().extensions.contains_key(&id));
    }

    #[test]
    fn the_run_script_wraps_the_source_on_lines_of_its_own() {
        assert_eq!(
            run_script(7, "go(); // trailing"),
            "window.__windhawkExtensions&&window.__windhawkExtensions.run(7,\
             function(windhawkExtension){\ngo(); // trailing\n});"
        );
    }

    // The message is the mod's text, so nothing in it may end the literal it is
    // carried in.
    #[test]
    fn the_deliver_script_carries_any_message_verbatim() {
        let message = "a\"b'c\\d\r\n`${e}`</script>\u{2028}\0\u{fffd}";
        let script = deliver_script(3, message);
        let literal = script
            .strip_prefix("window.__windhawkExtensions&&window.__windhawkExtensions.deliver(3,")
            .and_then(|rest| rest.strip_suffix(");"))
            .unwrap();

        assert_eq!(serde_json::from_str::<String>(literal).unwrap(), message);
    }

    #[test]
    fn the_bridge_drives_the_commands_and_defines_the_global() {
        let script = bridge_init_script();
        assert!(script.contains("addEventListener('DOMContentLoaded'"));
        assert!(script.contains("invoke('wh_extension_attach')"));
        assert!(script.contains("invoke('wh_extension_post', { messages: batch })"));
        let global = BRIDGE.strip_prefix("window.").unwrap();
        assert!(script.contains(&format!("Object.defineProperty(window, '{global}'")));
    }
}
