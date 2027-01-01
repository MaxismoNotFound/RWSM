# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

RWSM (Rust Windows Subsystem for macOS) runs macOS in a hidden VM of its own engine and shows Mac apps as Windows windows. Its runtime is Rust and its window WinUI 3. The attribution in `NOTICE` is required by the licence: keep it.

If a local `HANDOFF.md` exists, read it first: current state, open work and untested paths.

## Project rules

- Commit only when the work is complete and working. Never commit `HANDOFF*.md`.
- Changes to setup, runtime, app windows, input, storage, updates or devices need testing with a real macOS before merging ([CONTRIBUTING.md](CONTRIBUTING.md)). A green build does not prove them; say what was not tested.
- Use the user's own Mac, `Documents\macOS-Runtime`, for tests. Don't install a new macOS or make copies of the Mac for them.
- The RTX 4070 SUPER is the main GPU to test on (`gpu = "4070"` in the `[trial]` table of `vm.toml`).
- Never erase a user's runtime (macOS disk) to make a test pass.
- Borrowed code needs its source, commit and licence in `THIRD_PARTY_NOTICES.md` and `LICENSES/`.

## Efficient autonomous execution

- Work autonomously, but minimize unnecessary model interactions.
- Do not narrate every individual action or tool call.
- Do not send progress updates such as "Now checking...", "Next I'll..." or "I'm opening..." unless user input is required.
- Report progress only at meaningful milestones.
- Batch independent file inspections, edits, builds and tests whenever possible.
- Avoid repeatedly testing functionality that has already passed.
- Prefer automated tests and targeted verification over unnecessary GUI interactions.
- Use screen control only when visual verification is genuinely necessary.
- Do not retry successful operations without a concrete reason.
- Avoid redundant explanations and intermediate summaries.
- Keep the final report concise, including changes, tests, known limitations and any required user action.
- Never sacrifice correctness or skip essential tests just to save tokens.

## Commands

Needs Visual Studio with C++, CMake 3.25+ and Rust 1.95+ (MSVC). If `cmake`/`ctest` are not on PATH, use the copies under Visual Studio's `Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin`.

Full build and tests (what CI does). `build/native` keeps the generator it was configured with; configure only a new folder:

```powershell
cmake -S . -B build/native -A x64
```

```powershell
cmake --build build/native --config Release --parallel
```

```powershell
ctest --test-dir build/native -C Release --output-on-failure
```

Faster Rust-only loop, from `src`:

```powershell
cargo test --workspace --locked --target-dir ../build/cargo-dev
```

One test (`--lib` for the runtime library, `--bin rwsmd` for the service's own tests):

```powershell
cargo test -p rwsm-runtime --lib --locked --target-dir ../build/cargo-dev rounds_corners
```

Ignored tests need real hardware or a runtime (`-- --ignored`).

The shell test of the in-macOS installer script (CTest only includes it when `toolchains/msys64` exists), from the repo root:

```sh
bash tests/rwsm-stage-installer-tests.sh src/rwsm-guest/provision/rwsm-stage-installer.sh
```

- There is no lint gate. Do not run `cargo fmt`: the code is hand-formatted with long lines and it would rewrite nearly every file. `cargo clippy` currently reports existing errors and warnings.
- Close RWSM before building; loaded WinUI files fail the build with "os error 32".
- Running `RwsmManager.exe` from `build/native/bin/Release` also starts the real `rwsmd.exe`, which registers `.dmg`/`.pkg`/`.app` for the current user and stays in the tray (Quit there).
- A built program does not find the repo by itself. `RWSM_ROOT` sets the data folder (see `paths.rs`), and `runtime\rwsm-kext` in it comes from `build-release.ps1`. Apple's SMC key isn't in Git: without `cache/apple-smc.key` everything builds, but macOS can't start.
- Release folder: `packaging/build-release.ps1 -Version <v> [-NoZip]`. It deletes and recreates `dist/RWSM-<v>-win64`, so never install macOS there. The installer is `packaging/rwsm-setup.iss` (Inno Setup).

## Architecture

`src` is one Cargo workspace; CMake only calls Cargo, compiles the icon resource and copies WinUI's DLLs next to the programs.

- `rwsm-runtime`: a library plus `rwsmd.exe` (service), `rwsm.exe` (CLI) and `rwsmlaunch.exe` (target of every shortcut).
- `rwsm-vm`: RWSM's own VM engine, `rwsm-vm.exe <VM folder>`, which replaced QEMU in 0.3 ([docs/rust-vm-engine-plan.md](docs/rust-vm-engine-plan.md)). It answers QEMU's QMP commands, and runtimes still have names from that time (`reims-ctl`, `qemu.pid`, `reims-vgpu` in `vm.toml`): keep them, older runtimes have to work.
- `rwsm-gpu`: the engine's GPU: translates Apple's compiled shaders to SPIR-V and draws with Vulkan. On when `vm.toml` says `reims-vgpu`; compatible graphics otherwise ([docs/rust-vm-engine-gpu.md](docs/rust-vm-engine-gpu.md)).
- `rwsm-kext`: RWSM's own kernel extension for macOS, which the engine's GPU needs. It isn't part of the CMake build; `build-release.ps1` makes it and needs `rustup target add x86_64-apple-darwin`. `metal.rs` in `rwsm-runtime` fits it to a Metal driver that a macOS update brings.
- `rwsm-manager`: the window, `RwsmManager.exe`.

**The service owns everything.** The window, launcher and shortcuts are clients of `rwsmd` over HTTP on `127.0.0.1:17421`: client side in `api.rs`, routes in `bin/rwsmd/requests.rs`. Bodies are plain text, replies JSON with `ok`/`error`. Changing requests are handled one at a time. Requests from web pages are refused by checking Host, Origin and Sec-Fetch-Site; keep that. Port 17422 serves the Windows drives to macOS (`webdav.rs`).

**The VM.** `runtime.rs` is the only owner. `vm/` is its controller: `launch.rs` starts and stops the engine, which reads `vm.toml`, the single definition of the VM; `create.rs` makes a new VM, `apple.rs` downloads macOS's installer and `bootimage.rs` makes and updates the OpenCore image. The folder is still called `runtime\reims-ctl`, so that older runtimes keep working. The service talks to macOS through QMP (`qmp.rs`: keys, clicks, screenshots), SSH (`ssh.rs`) and the engine's shared memory (macOS's screen, `vm/frames.rs`).

**App windows** (`streamer/` then `compositor.rs`): `window-reporter.js` runs inside macOS and reports the windows over one SSH connection (`watch`); `capture` cuts each window out of the single picture of macOS's screen (with a graphics card a large hidden desktop, on which `separate` in `place.rs` keeps windows apart); `compositor.rs` draws them as borderless Windows windows; `input`/`actions` send user input back as USB keyboard and tablet.

**Setup** (`setup.rs`) installs macOS by driving Recovery: it types over QMP and recognizes screens in `screens.rs`, and clicks only screens it knows. Decisions without the VM are in `setup_rules.rs`. Test images are in `tests/fixtures/setup_assistant`.

**Code that runs inside macOS** is in `src/rwsm-guest` (shell scripts, LF line endings required). The release folder ships it, and the service copies it into the VM.

**Window UI** (`rwsm-manager`, `windows-reactor` 0.101.0, copied into `src/vendor` to add looping animations): every click, reply or timer is a `Msg` closure that mutates `App`, and the view is rebuilt from it. `api` calls block, so run them with `task`. The window never shows virtualization vocabulary.

Traps:

- `rwsmd` finds the window by title and class (`manager_window` in `win.rs`); change it together with `TITLE` in `main.rs`.
- Keep `impl Drop for App` in `main.rs`; without it WinUI crashes on close.
- RWSM's folder path can be at most 58 characters because of the control sockets' paths (`path_problem` in `storage.rs`).

## Translations

English strings in the code are the keys. A new translatable string is appended to `packaging/i18n/keys.json` (the `.txt` files refer to it by line index, so never reorder) and added to every `<lang>.txt` (`N|text`; `dN|text` for patterns with a value) and to `zh.json`. A string missing from `keys.json` silently stays English in all languages.
