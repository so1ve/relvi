# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.5](https://github.com/so1ve/relvi/compare/relvi-v0.1.4...relvi-v0.1.5) - 2026-12-31

### Other

- *(deps)* update rust crate serde_json to v1.0.158 ([#34](https://github.com/so1ve/relvi/pull/34))
- *(deps)* update rust crate ureq to v3.6.1 ([#33](https://github.com/so1ve/relvi/pull/33))
- *(deps)* update rust crate rustix to v1.1.7 ([#31](https://github.com/so1ve/relvi/pull/31))

## [0.1.4](https://github.com/so1ve/relvi/compare/relvi-v0.1.3...relvi-v0.1.4) - 2026-12-22

### Added

- *(clipboard)* preserve custom MIME formats in history

### Fixed

- improve automatic paste reliability and terminal support
- prevent emoji picker from overflowing palette width

### Other

- *(clipboard)* use wl-clipboard-watch writer
- *(deps)* update rust crate serde to v1.0.230 ([#29](https://github.com/so1ve/relvi/pull/29))
- *(deps)* update rust crate serde_json to v1.0.157 ([#28](https://github.com/so1ve/relvi/pull/28))
- *(deps)* update rust crate ureq to v3.6.0 ([#27](https://github.com/so1ve/relvi/pull/27))
- *(deps)* update rust crate clap to v4.6.10 ([#26](https://github.com/so1ve/relvi/pull/26))
- pin firn@v1 and push explicit build outputs
- migrate binary cache from oranc to firn

## [0.1.3](https://github.com/so1ve/relvi/compare/relvi-v0.1.2...relvi-v0.1.3) - 2026-11-22

### Added

- add a Home Manager module
- implement systemd app scopes support ([#11](https://github.com/so1ve/relvi/pull/11))
- *(clipboard)* support more image types based on system GdkPixbuf decoders
- allow using double click to insert selected entry and close launcher
- improve clipboard history UI

### Fixed

- offer PNG when copying non-PNG clipboard images
- cancel app launch when releasing the pointer outside the row
- *(nix)* add `xdg-terminal-exec` to PATH
- *(launcher)* do not change selection on hover
- *(clipboard)* do not rely on `mime_type` to detect image filetype
- avoid unwanted minimum height limitation
- keep moving selection when scrolling list using keyboard
- preserve selection and focus while scrolling

### Other

- *(deps)* update rust crate clap to v4.6.9 ([#23](https://github.com/so1ve/relvi/pull/23))
- *(deps)* update all non-major dependencies to v4.6.8 ([#22](https://github.com/so1ve/relvi/pull/22))
- migrate Nix cache to GHCR
- remove useless descriptions
- *(deps)* update rust crate ureq to v3.5.2 ([#18](https://github.com/so1ve/relvi/pull/18))
- *(deps)* lock file maintenance ([#17](https://github.com/so1ve/relvi/pull/17))
- *(deps)* update rust crate ureq to v3.5.1 ([#16](https://github.com/so1ve/relvi/pull/16))
- *(deps)* lock file maintenance ([#15](https://github.com/so1ve/relvi/pull/15))
- *(deps)* update rust crate rustix to v1.1.6 ([#14](https://github.com/so1ve/relvi/pull/14))
- *(deps)* lock file maintenance ([#13](https://github.com/so1ve/relvi/pull/13))
- *(deps)* update rust crate ureq to v3.5.0 ([#12](https://github.com/so1ve/relvi/pull/12))
- *(deps)* lock file maintenance ([#10](https://github.com/so1ve/relvi/pull/10))
- *(deps)* update rust crate serde_json to v1.0.154 ([#8](https://github.com/so1ve/relvi/pull/8))

## [0.1.2](https://github.com/so1ve/relvi/compare/relvi-v0.1.1...relvi-v0.1.2) - 2026-10-07

### Added

- bump polysearch
- *(clipboard, emoji)* split `Enter` and `Ctrl + C` behavior
- use zwp virtual keyboard protocol instead of wtype and remove
- insert emoji into the previous application

### Fixed

- reset state when reopening launcher
- keep pickers open after copying
- do not trigger `value-changed` to avoid focus change

## [0.1.1](https://github.com/so1ve/relvi/compare/relvi-v0.1.0...relvi-v0.1.1) - 2026-09-30

### Added

- emoji picker
- refine clipboard history ui
- *(clipboard)* support previewing images
- refine clipboard view ui
- clipboard history

### Fixed

- keep the selected row fully visible while scrolling
- correctly calculate selection when scrolled out of bounds

### Other

- update description
- introduce tracing for logging
- use `kbd` for keyboard hints
- extract `keybindings` macro and use `attach` for a better method name
- cleanup reductant build step
- add release-plz
- configure renovate
