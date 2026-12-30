# RWSM's own VM engine, GPU and controller in Rust

## Context

Until 0.2.9 RWSM ran macOS in a patched QEMU (C) with the `reims-vgpu` graphics library, controlled by `reims-ctl` and `reims-util`. You want all of it replaced by RWSM's own code:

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
- **Existing macOS 27 builds made with Liberator** are not carried over to the new engine. Their files are never deleted by an update: the installer of 0.3 refuses such a runtime before it replaces anything.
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
| USB | xHCI, keyboard, tablet, payload stick, real devices | UsbDk's own DLL, which the user installs, as iPhones need it today; `nusb` would add nothing to it |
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
1. **Controller, still on QEMU. Done on 29 December 2026.** Also removes ARM PC support. *Gate: the copied Mac starts, stops and changes graphics with its identity unchanged; setup passes from 0 % to 100 % with a real download and one interruption. Then `reims-ctl` and `reims-util` leave the release.*
   - **Your decision: done without the full setup.** The copied Mac passed its part of the gate. The download passed with interruptions, and an earlier build got as far as starting macOS's installer. The rest of setup, up to 100 %, wasn't tested with the new controller.
   - Also not tested: speed against phase 0, updating from 0.2.9, uninstalling, AMD processors and Windows 10.
   - A PC with an ARM processor that updates itself from 0.2.9 tries again at every start, because the new installer refuses it. The release notes have to say so.
2. **Fast Mac boots in the new engine. Done on 29 December 2026.** Hypervisor, chipset, firmware tables, disk, input, network, plain screen. *Gate: macOS 26 answers over SSH, and the disk checks clean after 20 start/stop cycles.*
   - **Passed on your own Mac**, started and stopped by RWSM's controller: 20 of 20 cycles, SSH after 6 to 10 s (phase 0 measured 9.0 s with QEMU, by another script), off after 7 to 11 s, the disk clean each time and macOS's own check of both volumes fine.
   - Other than planned: qcow2 and the network are RWSM's own code instead of `imago` and `consomme`, the boot image is a virtio disk instead of AHCI, and there are no doorbells yet.
   - Killed in the middle of writing, five times: no flushed file was lost. A sudden power-off within about a second of macOS's start can turn SSH off inside macOS, because macOS rewrites that setting at every start without flushing it. It happened a few times in roughly 100 such power-offs with this engine and never in about 130 with QEMU, whose test runs left out `discard=unmap`.
   - Not tested: AMD processors, Windows 10, macOS other than 26, and long use.
3. **Everything except the GPU.** Shared-memory screen, sound, pause, setup, compaction, USB. *Gate: setup from 0 % to 100 %; an iPhone pairs and survives reconnecting; compatible graphics is usable.*
   - **Built on 29 December 2026; the gate is still open.** Two parts need you: setup from 0 % to 100 % (a new macOS installation) and an iPhone (with UsbDk installed).
   - **Works on your own Mac:** app windows over shared memory; pauses of up to five minutes with the clock right afterwards; sound output; a USB stick plugged in, pulled out early and kept over a restart; starting the installed macOS's Recovery as setup does, with setup's stick and a writable installer disk.
   - Key to pixel in TextEdit: median 18 to 21 ms in three runs (phase 0 measured 20.0 ms with QEMU). RWSM's window code adds about 9 ms in Calculator.
   - Compacting your Mac's disk, read only and written elsewhere: 37.6 GB to 30.3 GB in 43 s, same content, no errors in `qemu-img check`.
   - The rest of phase 0's figures weren't measured again: that script needs a copy of the Mac.
   - Limits: no isochronous USB transfers (cameras, USB sound), and UsbDk always uses a device's first configuration, so an iPhone may not switch as macOS wants. Without UsbDk the window says to install it.
   - Also not tested: any real USB device, the microphone, whether the sound was audible, the whole service with its window, AMD processors and Windows 10.
4. **GPU, desktop.** First the proof that Apple's driver starts and talks to our device. *Gate: macOS 26's desktop is drawn by the PC's GPU.*
   - **The proof passed on 29 December 2026.** Apple's driver starts on our device, sets up its queues, passes commands on, and WindowServer picks it as its Metal GPU. The renderer works since the same day: a Mac program's triangle has the right pixels on this PC's two GPUs. The desktop, Dock and icons are on the screen since 30 December, with RWSM's own small kernel extension, which adds a method to Apple's driver inside macOS. RWSM puts it into the start image: [rust-vm-engine-gpu.md](rust-vm-engine-gpu.md).
5. **GPU, apps, and the switch.** *Gate: Metal works in macOS, with app windows, Mac mode and Safari; no baseline figure is worse; an update over an existing install; you test normal use (changed by the user on 2026-12-29; before, also reference pictures, an AMD PC and Windows 10, which early users test now). Then QEMU and `reims-vgpu` leave the release, with their patches and notices.*
   - **Switched on 30 December 2026 for RWSM 0.3, by your decision.** `rwsm-vm` is the only engine. QEMU, `reims-vgpu`, their patches and the macOS 27 builder, which needed both, are gone.
   - **Open:** setup from 0 % to 100 % with a real installation, an update over an existing install, real USB devices, AMD processors and Windows 10.
6. **ARM Mac boots.** *Gate: macOS 27 installs from Apple's image and answers over SSH.*
7. **macOS 27 daily use.** GPU, input, sound, network, USB, setup, app windows. *Gate: RWSM's functions pass on 27.*
8. **Speed of the ARM Mac.** *Gate: faster than QEMU's emulator on this PC, with figures for you.*

## Changes to existing files

- **Phase 1:** `reims.rs` (replaced) and its callers `runtime.rs`, `setup.rs`, `storage.rs`, `diagnostics.rs`, `opencore.rs`, `qemu.rs`, `usb.rs`, `bin/rwsmd/main.rs`; `create_failure` in `setup_rules.rs` takes typed errors; `is_arm64` and `runtime_emulated` in `host.rs` go. `rwsm.exe` gets a hidden `vm stop` for the uninstaller.
- **Folders stay as they are** (`runtime\reims-ctl\vms\rwsm-default`, moved-storage links, `runtime\config`), so updates touch no user data.
- **Phases 2 to 5:** `streamer/capture.rs`, `graphics.rs`, `qemu.rs` (removed at the switch).
- **Phases 6 and 7:** macOS 27 comes back as a normal setup, with the window's macOS 27 page, `apps.rs`' ARM label, and the translations.
- **Build and release:** `src/Cargo.toml`, `CMakeLists.txt`, `ci.yml`, `packaging/build-release.ps1`, `copy-licenses.ps1`, `rwsm-setup.iss` (in-use check, stop at uninstall, removal of old programs, refusal on ARM PCs).
- **Documents:** `THIRD_PARTY_NOTICES.md`, `LICENSES/`, `README.md`, `docs/PERFORMANCE.md`, `CLAUDE.md`. `NOTICE` keeps its attribution.

## Verification

- **Automatic, no macOS:**
  - Controller: `vm.toml` round trips on real files; boot image compared with one from `reims-util`; checksum failure and resume against a local test server.
  - Engine: tests per device; qcow2 checked by the real `qemu-img` as a test tool only (random writes, discards, kill in mid-write).
  - GPU: small Metal shaders and scenes compared with stored reference results, with Vulkan's validation layer on.
  - ARM processor: instruction tests against ARM's published behaviour, and interpreter against compiler on random code.
  - Run with the existing `cargo test` and CTest commands.
- **Real macOS:** every gate, on the user's own Mac, `Documents\macOS-Runtime` (changed by the user on 2026-12-29; before, only on copies). Nothing is installed in `dist`.
- **Speed:** the phase 0 script again after phases 1, 3, 5 and 8, on the same PC, alternating engines.
- **Needs you:** an iPhone, and a test of normal use. AMD PCs and Windows 10 are tested by early users.
- **Unknown until tried:** Apple Account, App Store and iMessage in macOS 27 on the ARM Mac.

## Working rules

- Phase 1 must edit `setup.rs` and `setup_rules.rs`, which hold your uncommitted changes. I work in a separate worktree from the last commit, so yours stay untouched, and merging them is agreed with you at the end of phase 1.
- Approval starts phase 0. I then stop with the figures for your decision on macOS 27, and phase 1 follows after your answer. I also stop at any failed gate.
