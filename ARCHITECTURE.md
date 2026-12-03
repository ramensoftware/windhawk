# Windhawk architecture

This document covers the technical details of Windhawk. For a general overview, see [the README](README.md).

## High level architecture

![High level architecture diagram](diagram.png)

For technical details about the global injection and hooking method that is used, refer to the following blog post: [Implementing Global Injection and Hooking in Windows](https://m417z.com/Implementing-Global-Injection-and-Hooking-in-Windows/).

Code which demonstrates the global injection and hooking method can be found in this repository: [global-inject-demo](https://github.com/m417z/global-inject-demo).

## Source code

The Windhawk source code can be found in the `src` folder, which contains the following subfolders:

* `windhawk`: The code of the main `windhawk.exe` executable and the 32-bit and 64-bit `windhawk.dll` engine libraries.

* `windhawk-core`: A Rust workspace with the core logic shared by all front-ends, such as installing, compiling and listing mods, built as `windhawk-core.dll`. It also contains the native management UI (`windhawk-ui.exe`, a Tauri app), the command line tool (`windhawk-cli.exe`), and the Node-API bridge that the VS Code extension uses to load the core.

* `windhawk-frontend`: The React UI, displayed both by the native management UI and by the VS Code extension.

* `windhawk-vscode`: The code of the VS Code extension that hosts the UI and the mod editor inside VS Code.

* `windhawk-webview-ipc-contract`: The definition of the messages exchanged between the UI and its host (the native management UI or the VS Code extension).

A simple way to get started is by extracting the portable version of Windhawk with the official installer, building the part of Windhawk that you want to modify, and then replacing the corresponding files in the portable version with the newly built files.
