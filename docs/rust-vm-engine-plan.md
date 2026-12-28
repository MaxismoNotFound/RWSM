# RWSM's own VM engine, GPU and controller in Rust

## Context

RWSM runs macOS in a patched QEMU (C) with the `reims-vgpu` graphics library, controlled by `reims-ctl` and `reims-util`. You want all of it replaced by RWSM's own code:

- **Everything is rewritten:** VM, virtual GPU, controller. Nothing depends on QEMU or `reims-ctl` at the end.
- **Speed and size first**, in Rust, under **Apache-2.0**.
- **USB devices (iPhone, iPad, Bluetooth) and compatible graphics** stay.
- **Windows on ARM PCs is dropped.**
- **macOS 26 stays at full speed, and macOS 27 runs unmodified on a real emulated ARM Mac**, without Liberator and without needing macOS 26 first.

Outcome: one program, `rwsm-vm.exe`, that runs both kinds of Mac. Existing macOS 26 installations keep working without reinstalling.

### What to know before approving

- **This is a very large project.** The GPU code to replace is about 32 MB of source without its separate test files; all of RWSM's own Rust is about 1 MB. RWSM's version covers less, but the GPU and the ARM Mac are each bigger than everything RWSM has today. There are 9 phases, each with a pass/fail gate, and the early ones are useful alone.
- **macOS 27 will be much slower than macOS 26.** Every instruction is translated. With QEMU's emulator, another project measured 100 to 115 s until macOS 27 accepted a login on a Ryzen 7. Phase 0 measures what a new translator could reach, before the big work starts.
- **The GPU depends on one unproven idea:** using the graphics driver Apple already ships in macOS for virtual Macs. Then RWSM needs no Mac drivers of its own, and the same virtual GPU could serve 26 and 27. But Apple doesn't document how that driver talks to the device. Phase 4 proves it first.
  - *If it fails, I stop and ask you.* The other way is own Mac drivers, which can't be fully Rust, need Apple's Xcode to build, and need changes to macOS 27's start.
- **Lost at first:** video decoding on the GPU (macOS then does it on the processor), and the start chime.
- **Not rewritten:** UEFI firmware (OVMF, from EDK2) and OpenCore, which run inside the macOS 26 VM. Neither is part of QEMU or `reims-ctl`.
- **Apple's SMC key**, a fixed text macOS 26 checks at start, is inside `reims-ctl` today. I'd keep it out of Git and read it from a local file at build time.
- **Existing macOS 27 builds made with Liberator** are not carried over to the new engine. Their files are never deleted by an update.
- **ARM PC users** can stay on the last version that supports them. The new installer refuses there before replacing anything.
- **Commits:** approving this plan also allows one local commit per passed phase on the branch `rust-vm-engine`, with nothing pushed. Tell me if you don't want that.

**Licence rule:** no code is copied or ported from QEMU, `reims-ctl`, `reims-util`, `reims-vgpu`, `metal2vulkan`, Ambrosia, Liberator or RWSM's own QEMU patches. While planning I read parts of the source and documentation of some of them, so new code is written from file formats, observed behaviour and these sources, not with theirs open: hardware, ARM, Vulkan and SPIR-V specifications, Microsoft's and Apple's public documentation, XNU's source for facts, EDK2 and OpenCorePkg (BSD), OpenVMM (MIT), rust-vmm.

## Design

### 1. Controller: inside `rwsm-runtime`, no separate program

`src/rwsm-runtime/src/reims.rs` becomes a module `vm/`. Callers use functions instead of running a program and searching its text output.

| Part | Content |
| --- | --- |
| `config` | Typed read and safe write of the existing `vm.toml`; unknown lines are kept |
| `launch` | Engine arguments in one place; start, normal shutdown, forced stop, error reasons |
| `create` | Folder, disk, firmware, installer; continues an interrupted setup |
| `apple` | Apple's catalog and restore images, resumable download checked against Apple's checksums, macOS 26 installer image (GPT + HFS+) |
| `bootimage` | OpenCore image (GPT + FAT32), settings, Mac identity, boot menu on/off |

- Existing Macs keep their identity (serial, MLB, UUID, ROM), read from the old boot image. That image is kept until the new one has started.
- **Reused:** WinHTTP download and `sha256` in `updater.rs` (moved to a shared module, with resume added), `child.rs`, `qmp.rs`, `log.rs`, `opencore.rs`, `storage.rs`. New crates: `toml_edit`, `plist`, `flate2`, `zip`, `ruzstd`.

### 2. Engine: new workspace crate `src/rwsm-vm`

| Part | Content | Reuse |
| --- | --- | --- |
| Control | Arguments, start/stop/pause, input, USB plug; keeps the QMP commands RWSM sends, so `qmp.rs` stays | `serde_json` |
| Fast Mac (26) | Windows hypervisor, q35 chipset, interrupts, timers, fw_cfg, ACPI, SMBIOS, Apple SMC. Same hardware as today | `windows-sys`, `acpi_tables`, OpenVMM parts |
| ARM Mac (27) | See section 4 | |
| Disk | qcow2, virtio-blk, AHCI; create, convert (incl. dmg), compact, check, without `qemu-img.exe` | `imago` (MIT) |
| Network | virtio-net, NAT with DHCP/DNS, SSH forward | OpenVMM's `consomme` (MIT), else `smoltcp` |
| USB | xHCI, keyboard, tablet, payload stick, real devices | `nusb`; UsbDk's own DLL, as iPhones need it today |
| Sound | virtio-sound to WASAPI | `windows` crate |

Speed comes from: hypervisor doorbells that wake device threads without stopping a virtual CPU, no global lock, no helper programs at start, and frames in memory shared with `rwsmd` (with an event and changed area) instead of VNC's copies.

### 3. GPU: new workspace crate `src/rwsm-gpu`, linked into the engine

| Part | Content |
| --- | --- |
| Device | The virtual GPU Apple's built-in driver expects: PCI form for the fast Mac, memory-mapped form for the ARM Mac |
| Shaders | Reads Apple's compiled Metal shaders and translates them to SPIR-V, with a cache on disk |
| Renderer | Metal's resources, passes, pipelines and synchronisation on Vulkan (`ash`) |
| Display | Sizes, cursor, frames into shared memory; a small UEFI display driver for OpenCore's screen |
| Compatible graphics | Plain framebuffer without Vulkan |

Order of features follows what macOS needs: desktop, then Safari and Apple's apps, then 3D apps. An unsupported feature gives a clear log line and an error to the app, never a silently wrong picture.

### 4. ARM Mac for macOS 27

- **Hardware:** the virtual Mac Apple's restore image already contains a description for (`VirtualMac2,1`): interrupt controller, timers, clock, serial, AES, PCIe with virtio devices, xHCI.
- **Processor:** ARMv8 with Apple's pointer authentication. An interpreter for cold code and a compiler for hot code (`cranelift`), one host thread per virtual CPU, translated code cached. Intel's stricter memory order means ARM code needs few extra barriers.
- **Start:** the engine loads macOS's kernel itself, so no separate firmware is needed.
- **Install:** straight from Apple's restore image (about 25.6 GB) to a new disk: unpack, write the APFS volumes, request Apple's restore ticket as a normal restore does. Then RWSM's account, SSH and window reporter, as for macOS 26.
- **In RWSM:** 26 and 27 are two Macs with their own disks. One runs at a time, chosen in Settings > macOS 27.

**Known traps:** `imago` can't read zstd, which RWSM's disk compaction writes, so decode with `ruzstd` and write zlib from then on. AMD PCs (timer and MSR faults), Windows 10 (startup of extra CPUs, no partition reset) and CPUID leaf 4 (macOS 26 panics without it) each need their own handling.

**Left out:** Windows on ARM, macOS other than 26 and 27, Intel HDA sound, VNC, snapshots, terminal interface, S3 sleep, Apple's Neural Engine.

## Phases and gates

0. **Baseline and proofs. Done on 29 December 2026.** Copy the Mac to a test folder (39 GB; 580 GB free). Measure start time, key-to-pixel, idle CPU, memory, disk and graphics speed, stripped sizes. Prove doorbells. Build a small ARM translator prototype and measure it against the real processor. *Gate: figures recorded, and you decide from the ARM figure whether 27 is still worth it.*
   - **Decision: macOS 27 stays in the plan.** The translator prototype takes 3.4 times as long as the PC's own processor and is 2.7 times as fast as QEMU's emulator, measured with small test programs, not with macOS.
   - Doorbells work, but Windows can't close a VM whose doorbell was flooded. Phase 2 starts without them until that is solved.
   - All figures: [rust-vm-engine-phase0.md](rust-vm-engine-phase0.md).
1. **Controller, still on QEMU.** Also removes ARM PC support. *Gate: the copied Mac starts, stops and changes graphics with its identity unchanged; setup passes from 0 % to 100 % with a real download and one interruption. Then `reims-ctl` and `reims-util` leave the release.*
2. **Fast Mac boots in the new engine.** Hypervisor, chipset, firmware tables, disk, input, network, plain screen. *Gate: macOS 26 answers over SSH, and the disk checks clean after 20 start/stop cycles.*
3. **Everything except the GPU.** Shared-memory screen, sound, pause, setup, compaction, USB. *Gate: setup from 0 % to 100 %; an iPhone pairs and survives reconnecting; compatible graphics is usable.*
4. **GPU, desktop.** First the proof that Apple's driver starts and talks to our device. *Gate: macOS 26's desktop is drawn by the PC's GPU.*
5. **GPU, apps, and the switch.** *Gate: app windows, Mac mode, Safari and a set of Metal test apps match reference pictures; no baseline figure is worse; a day of normal use; an update over an existing install; runs on an AMD PC and on Windows 10. Then QEMU and `reims-vgpu` leave the release, with their patches and notices.*
6. **ARM Mac boots.** *Gate: macOS 27 installs from Apple's image and answers over SSH.*
7. **macOS 27 daily use.** GPU, input, sound, network, USB, setup, app windows. *Gate: RWSM's functions pass on 27. Then the Liberator build leaves RWSM.*
8. **Speed of the ARM Mac.** *Gate: faster than QEMU's emulator on this PC, with figures for you.*

## Changes to existing files

- **Phase 1:** `reims.rs` (replaced) and its callers `runtime.rs`, `setup.rs`, `storage.rs`, `diagnostics.rs`, `opencore.rs`, `qemu.rs`, `usb.rs`, `bin/rwsmd/main.rs`; `create_failure` in `setup_rules.rs` takes typed errors; `is_arm64` and `runtime_emulated` in `host.rs` go. `rwsm.exe` gets a hidden `vm stop` for the uninstaller.
- **Folders stay as they are** (`runtime\reims-ctl\vms\rwsm-default`, moved-storage links, `runtime\config`), so updates touch no user data.
- **Phases 2 to 5:** `streamer/capture.rs`, `graphics.rs`, `qemu.rs` (removed at the switch). A temporary setting in `runtime\config` selects the engine until then.
- **Phases 6 and 7:** `macos27.rs` is rewritten as a normal setup; `src/rwsm-guest/macos27` goes; the window's macOS 27 page, `apps.rs`' ARM label, and the translations.
- **Build and release:** `src/Cargo.toml`, `CMakeLists.txt`, `ci.yml`, `packaging/build-release.ps1`, `copy-licenses.ps1`, `rwsm-setup.iss` (in-use check, stop at uninstall, removal of old programs, refusal on ARM PCs).
- **Documents:** `THIRD_PARTY_NOTICES.md`, `LICENSES/`, `README.md`, `docs/PERFORMANCE.md`, `CLAUDE.md`. `NOTICE` keeps its attribution.

## Verification

- **Automatic, no macOS:**
  - Controller: `vm.toml` round trips on real files; boot image compared with one from `reims-util`; checksum failure and resume against a local test server.
  - Engine: tests per device; qcow2 checked by the real `qemu-img` as a test tool only (random writes, discards, kill in mid-write).
  - GPU: small Metal shaders and scenes compared with stored reference results, with Vulkan's validation layer on.
  - ARM processor: instruction tests against ARM's published behaviour, and interpreter against compiler on random code.
  - Run with the existing `cargo test` and CTest commands.
- **Real macOS:** every gate, always on the copy or a fresh test Mac. `Documents\macOS-Runtime` is never opened for writing, and nothing is installed in `dist`.
- **Speed:** the phase 0 script again after phases 1, 3, 5 and 8, on the same PC, alternating engines.
- **Needs you:** an iPhone, an AMD PC and a Windows 10 PC, or testers who have them; and reference pictures from a real Mac if you can get them.
- **Unknown until tried:** Apple Account, App Store and iMessage in macOS 27 on the ARM Mac.

## Working rules

- Phase 1 must edit `setup.rs` and `setup_rules.rs`, which hold your uncommitted changes. I work in a separate worktree from the last commit, so yours stay untouched, and merging them is agreed with you at the end of phase 1.
- Approval starts phase 0. I then stop with the figures for your decision on macOS 27, and phase 1 follows after your answer. I also stop at any failed gate.
