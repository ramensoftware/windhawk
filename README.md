# Windhawk

**The customization marketplace for Windows and programs.** Customize the Windows taskbar, Start menu, File Explorer and more with community-made mods, or create your own in C++.

[![Latest release](https://img.shields.io/github/v/release/ramensoftware/windhawk)](https://github.com/ramensoftware/windhawk/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/ramensoftware/windhawk/total)](https://github.com/ramensoftware/windhawk/releases)
[![License](https://img.shields.io/github/license/ramensoftware/windhawk)](LICENSE)

![Windhawk home screen on Windows 11 with installed mods such as Windows 11 Start Menu Styler and Middle click to close on the taskbar](screenshot.png)

## Download

Download the installer from [the official website](https://windhawk.net/) or from [GitHub Releases](https://github.com/ramensoftware/windhawk/releases/latest). The installer can also extract a portable version.

Windhawk can also be installed with winget:

```
winget install --id RamenSoftware.Windhawk
```

## Features

* Browse and install mods from a catalog of community-made mods. The source code of every mod is available to view before installing it.
* Adjust mods through their settings, no coding required.
* Create your own mods in C++ with the built-in mod editor.
* Available in more than 30 languages.

For more details, see [the announcement](https://ramensoftware.com/windhawk).

## Popular mods

* [Windows 11 Taskbar Styler](https://windhawk.net/mods/windows-11-taskbar-styler): Customize the taskbar with themes contributed by others or create your own.
* [Windows 11 Start Menu Styler](https://windhawk.net/mods/windows-11-start-menu-styler): Customize the Start menu with themes contributed by others or create your own.
* [Windows 11 File Explorer Styler](https://windhawk.net/mods/windows-11-file-explorer-styler): Customize File Explorer with themes contributed by others or create your own.
* [Taskbar height and icon size](https://windhawk.net/mods/taskbar-icon-size): Control the taskbar height and icon size.
* [Vertical Taskbar for Windows 11](https://windhawk.net/mods/taskbar-vertical): Move the taskbar to the left or right side of the screen.
* [Taskbar Clock Customization](https://windhawk.net/mods/taskbar-clock-customization): Custom date and time format, weather, performance metrics, media player info and more.
* [Better file sizes in Explorer details](https://windhawk.net/mods/explorer-details-better-file-sizes): Show folder sizes and human-readable units in File Explorer.
* [Chrome/Edge scroll tabs with mouse wheel](https://windhawk.net/mods/chrome-wheel-scroll-tabs): Switch between browser tabs with the mouse wheel.

Browse all mods on [the official website](https://windhawk.net/mods).

## Creating mods

Each mod is a single C++ file that Windhawk compiles and loads into the programs the mod targets, where it can hook functions to change their behavior. To get started, refer to the following wiki pages:

* [Creating a new mod](https://github.com/ramensoftware/windhawk/wiki/Creating-a-new-mod)
* [Development tips](https://github.com/ramensoftware/windhawk/wiki/Development-tips)

To publish a mod, submit it to [the windhawk-mods repository](https://github.com/ramensoftware/windhawk-mods).

## Community and support

This repository is used to [report issues](https://github.com/ramensoftware/windhawk/issues) and to [discuss Windhawk](https://github.com/ramensoftware/windhawk/discussions). Before reporting an issue, please check [the troubleshooting page](https://github.com/ramensoftware/windhawk/wiki/Troubleshooting). For discussing Windhawk mods, refer to [the windhawk-mods repository](https://github.com/ramensoftware/windhawk-mods).

You're also welcome to join [the Windhawk Discord server](https://discord.com/servers/windhawk-923944342991818753) for a live discussion.

To help translate Windhawk, refer to [the windhawk-translate repository](https://github.com/ramensoftware/windhawk-translate).

## Technical details

For the architecture, the injection and hooking method, and an overview of the source code, see [ARCHITECTURE.md](ARCHITECTURE.md).

## License

Windhawk is free and open source software, licensed under the [GNU General Public License v3.0](LICENSE).
