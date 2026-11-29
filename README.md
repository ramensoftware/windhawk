# Windhawk

![Screenshot](screenshot.png)

Windhawk aims to make it easier to customize Windows programs. For more details, see [the official website](https://windhawk.net/) and [the announcement](https://ramensoftware.com/windhawk).

This repository is used to [report issues](https://github.com/ramensoftware/windhawk/issues) and to [discuss Windhawk](https://github.com/ramensoftware/windhawk/discussions). For discussing Windhawk mods, refer to [the windhawk-mods repository](https://github.com/ramensoftware/windhawk-mods).

You're also welcome to join [the Windhawk Discord channel](https://discord.com/servers/windhawk-923944342991818753) for a live discussion.

## Technical details

High level architecture:

<img src="diagram.png" alt="High level architecture diagram" width="700">

For technical details about the global injection and hooking method that is used, refer to the following blog post: [Implementing Global Injection and Hooking in Windows](https://m417z.com/Implementing-Global-Injection-and-Hooking-in-Windows/).

## Source code

The Windhawk source code can be found in the `src` folder, which contains the following subfolders:

* `windhawk`: The code of the main `windhawk.exe` executable and the 32-bit and 64-bit `windhawk.dll` engine libraries.

* `windhawk-core`: A Rust workspace with the core logic shared by all front-ends, such as installing, compiling and listing mods, built as `windhawk-core.dll`. It also contains the native management UI (`windhawk-ui.exe`, a Tauri app), the command line tool (`windhawk-cli.exe`), and the Node-API bridge that the VSCode extension uses to load the core.

* `windhawk-frontend`: The React UI, displayed both by the native management UI and by the VSCode extension.

* `windhawk-vscode`: The code of the VSCode extension that hosts the UI and the mod editor inside VSCode.

* `windhawk-webview-ipc-contract`: The definition of the messages exchanged between the UI and its host (the native management UI or the VSCode extension).

A simple way to get started is by extracting the portable version of Windhawk with the official installer, building the part of Windhawk that you want to modify, and then replacing the corresponding files in the portable version with the newly built files.

## Additional resources

Code which demonstrates the global injection and hooking method that is used can be found in this repository: [global-inject-demo](https://github.com/m417z/global-inject-demo).
