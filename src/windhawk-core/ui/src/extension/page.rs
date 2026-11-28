//! Running the channel's scripts in the main window's page, with what goes wrong in
//! them written to the log pane. They go to WebView2's `ExecuteScriptWithResult`
//! because it reports the exception that kept a script from compiling, which
//! Tauri's `eval` drops.

use tauri::WebviewWindow;
use tauri_runtime_wry::WebviewWryExt;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_21, ICoreWebView2ExecuteScriptResult,
};
use webview2_com::{ExecuteScriptWithResultCompletedHandler, take_pwstr};
use windows_core::{BOOL, HSTRING, Interface, PWSTR};
use windows_sys::Win32::System::Diagnostics::Debug::OutputDebugStringW;

/// Run extension `id`'s `script` in `window`'s page, and log what goes wrong with it.
pub(super) fn evaluate(window: &WebviewWindow, id: u64, script: String) {
    let _ = window.with_wry_webview(move |webview| {
        // SAFETY: the controller is the live one Tauri hands the closure; CoreWebView2
        // writes the core object through an out-pointer and errors rather than
        // misbehaving.
        let Ok(core) = (unsafe { webview.controller().CoreWebView2() }) else {
            return;
        };
        let script = HSTRING::from(script);
        let Ok(core) = core.cast::<ICoreWebView2_21>() else {
            // A runtime that predates ExecuteScriptWithResult runs the script
            // unreported.
            // SAFETY: `core` is the live ICoreWebView2, `script` a NUL-terminated wide
            // string, and the completion handler optional.
            let _ = unsafe { core.ExecuteScript(&script, None) };
            return;
        };
        let handler = ExecuteScriptWithResultCompletedHandler::create(Box::new(
            move |_, result: Option<ICoreWebView2ExecuteScriptResult>| {
                if let Some(problem) = result.as_ref().and_then(problem) {
                    report(id, &problem);
                }
                Ok(())
            },
        ));
        // SAFETY: `core` is the live ICoreWebView2_21, `script` a NUL-terminated wide
        // string, and `handler` a valid completion handler.
        let _ = unsafe { core.ExecuteScriptWithResult(&script, &handler) };
    });
}

/// What went wrong in a script, by WebView2's `result` for it. An exception that
/// escaped a run script kept it from compiling, as `run` catches what the
/// extension's script throws and returns its text.
fn problem(result: &ICoreWebView2ExecuteScriptResult) -> Option<String> {
    let mut succeeded = BOOL::default();
    // SAFETY: `result` is the live result WebView2 handed the handler; Succeeded writes
    // through an out-pointer and errors rather than misbehaving.
    unsafe { result.Succeeded(&mut succeeded) }.ok()?;
    if succeeded.as_bool() {
        let (mut text, mut is_string) = (PWSTR::null(), BOOL::default());
        // SAFETY: as above, writing a CoTaskMem-allocated string, which take_pwstr
        // frees, and whether the result is one.
        let read = unsafe { result.TryGetResultAsString(&mut text, &mut is_string) };
        let text = take_pwstr(text);
        return (read.is_ok() && is_string.as_bool()).then(|| format!("the script threw: {text}"));
    }

    // SAFETY: as above.
    let exception = unsafe { result.Exception() }.ok()?;
    let (mut name, mut message) = (PWSTR::null(), PWSTR::null());
    let (mut line, mut column) = (0, 0);
    // SAFETY: `exception` is the live exception of `result`; each getter writes
    // through its out-pointer, leaving it as it was on failure, and the strings are
    // CoTaskMem-allocated, which take_pwstr frees.
    unsafe {
        let _ = exception.Name(&mut name);
        let _ = exception.Message(&mut message);
        let _ = exception.LineNumber(&mut line);
        let _ = exception.ColumnNumber(&mut column);
    }
    Some(compile_error(
        &take_pwstr(name),
        &take_pwstr(message),
        line,
        column,
    ))
}

/// The report of the exception `name` with `message` that kept a run script from
/// compiling, at `line` and `column` of it counted from 0. The extension's source
/// starts on the run script's second line, so `line` is the source's own counted
/// from 1.
fn compile_error(name: &str, message: &str, line: u32, column: u32) -> String {
    format!(
        "the script did not compile: {name}: {message} (line {line}, column {})",
        column + 1
    )
}

/// Write `message` about extension `id` to the log pane, which captures `[WH] `
/// debug output.
fn report(id: u64, message: &str) {
    let line: Vec<u16> = format!("[WH] windhawk-ui extension {id}: {message}\n")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: `line` is a NUL-terminated wide string that outlives the call, which
    // only copies it to whatever debugger or capture is listening.
    unsafe { OutputDebugStringW(line.as_ptr()) };
}

#[cfg(test)]
mod tests {
    use super::super::run_script;
    use super::*;

    #[test]
    fn a_compile_error_is_placed_in_the_extensions_own_source() {
        let script = run_script(1, "first();\nsecond(;");
        let line = script.lines().position(|line| line == "second(;").unwrap();
        assert_eq!(
            compile_error("SyntaxError", "Unexpected token ';'", line as u32, 7),
            "the script did not compile: SyntaxError: Unexpected token ';' (line 2, column 8)"
        );
    }
}
