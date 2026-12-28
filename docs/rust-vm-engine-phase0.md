# RWSM's own VM engine: phase 0 figures

Measured on 28 and 29 December 2026 for [the plan](rust-vm-engine-plan.md). The programs are in `tests/bench`. The baseline is what phase 5 is compared with ("no baseline figure is worse").

**PC:** Core i7-14700K (20 cores, 28 threads), 32 GB, GeForce RTX 4070 SUPER, NTFS, Windows 11 build 26300.
**Mac:** a copy of a normal RWSM Mac: macOS 26.7.5, 8 processors, 5 GB, 1920x1080, virtio disk, `reims-vgpu`. Programs of release 0.2.9.

## Baseline with QEMU

| | Median | 5 % to 95 % |
|---|---|---|
| Starting the VM program | 2.2 s | 2.2 to 2.3 |
| Off to SSH | 9.0 s | 8.9 to 9.1 |
| Off to desktop | 13.5 s | 13.1 to 13.7 |
| Shutdown | 9.2 s | 8.9 to 9.8 |
| Key to pixel (200 keys in TextEdit) | 20.0 ms | 12.1 to 28.1 |

Five starts; the Mac was started before, so Windows had parts of its disk in memory. The rest was measured once in the fifth start:

| | |
|---|---|
| Idle CPU, 3 minutes after the desktop | 5.3 % of one core (19.7 % in a trial run) |
| CPU while paused | 0.47 % of one core |
| Resume to an answer over SSH | 41 ms |
| Memory of the VM program | 5716 MiB, of that 2088 private; after the tests 6025 and 2682 |
| Network | from macOS 100 MB/s, to macOS 439 MB/s |
| Integer steps | one core 875, 8 cores 6877 million/s |
| System call | 241 ns |
| Two threads waking each other | 20.1 us |
| 1 ms sleep ends late by | 286 us |
| Touching 1 GiB of new memory | 841 ms |
| Starting a program | 1.50 ms |
| Disk | write 1346 MB/s, again 1446, read 2168 |
| 4K random reads | 11,337/s one at a time, 21,976/s with 32 |
| 4K write and full sync | 5.0 ms |
| Metal: shaders and pipelines from source | 473 ms (107 ms in a trial run) |
| Metal: round trip | 186 us |
| Metal: compute | 5789 GFLOPS |
| Metal: upload | 15.4 GB/s (8.6 in a trial run) |
| Metal: 1080p with 10,000 squares | 921 frames/s in 1 draw, 736 in 2000 draws |

Where the trial run differed a lot, a comparison needs several runs.

| Program | In release 0.2.9 | Without debug information |
|---|---|---|
| `qemu-system-x86_64.exe` | 67.2 MB | 52.5 MB |
| `reims-ctl.exe` | 73.2 MB | 17.9 MB |
| `reims-util.exe` | 32.9 MB | 4.2 MB |
| `reims-vgpu-compile.exe` | 2.6 MB | 1.8 MB |
| `qemu-img.exe` | 2.2 MB | 1.9 MB |

QEMU's DLLs are not counted.

Found on the way: a Mac program marked as built with an old SDK gets its shaders from Metal in another container, which `reims-vgpu` refuses. Phases 4 and 5 have to handle both.

## Doorbells

A write by the Mac to a device's address can wake the device's thread without leaving the VM. It works:

| | Each write leaves the VM | Doorbell |
|---|---|---|
| Exits for 200,000 writes | 200,001 | 1 |
| Time the virtual processor loses per write | 4.6 to 5.8 us | 0.7 to 0.9 us |
| Write to the device's answer | 5.5 to 8 us | 7.5 to 9 us |

So a doorbell saves 4 to 5 us of processor time per write, but the device doesn't answer sooner.

**Open problem for phase 2:** once the Mac has written faster than the device took the rings, Windows never returns from removing the doorbell or the VM, and the process can't be ended until Windows restarts. This happened with both programming interfaces, in nearly every try. Without such a flood, three of three runs ended cleanly. Until there is a safe way, the engine starts without doorbells and takes the exits. Windows 10 and AMD were not tried.

## ARM translator

The prototype (`tests/bench/src/bin/arm`) is an interpreter for cold code and a compiler with Cranelift for hot code, on four other threads. The same 11 programs ran on the PC's processor, in QEMU 11.1.90's ARM emulator, and in the prototype. All results were equal. Median of five runs in ms; "signed" is with signed return addresses, as in macOS's own programs:

| Program | PC | QEMU | Prototype | QEMU, signed | Prototype, signed | Prototype, signed, no memory checks |
|---|---|---|---|---|---|---|
| Integer | 41 | 56 | 40 | 56 | 41 | 42 |
| Sort | 12 | 65 | 59 | 75 | 59 | 22 |
| Hash table, 32 MB | 45 | 697 | 159 | 696 | 158 | 74 |
| Calls | 80 | 341 | 192 | 782 | 206 | 140 |
| Text | 14 | 141 | 105 | 213 | 113 | 60 |
| SHA-256 | 42 | 128 | 126 | 128 | 128 | 68 |
| Floating point | 10 | 167 | 23 | 168 | 25 | 16 |
| Copy | 52 | 723 | 154 | 710 | 155 | 69 |
| Atomics | 42 | 33 | 53 | 33 | 53 | 45 |
| 4000 functions, 8 times each | 1.7 | 282 | 13 | 283 | 15 | 13 |
| 4000 functions, 200 times each | 35 | 689 | 251 | 718 | 267 | 250 |
| **Slower than the PC, the nine hot programs** | 1 | 5.3 | **2.7** | 6.1 | **2.8** | 1.7 |
| **Slower than the PC, all** | 1 | 8.1 | **3.3** | 9.2 | **3.4** | 2.2 |

(Geometric means.)

- The prototype takes **3.4 times** as long as the PC's own processor and is **2.7 times as fast as QEMU's emulator**, with signed code. Code that runs only a few times, which starting macOS has much of, is about 18 times as fast as in QEMU.
- The last column leaves out the check of every memory access. It is the best case for letting the processor's own page tables do that check, for example by running translated code inside a VM. That is an idea for phase 8, not proven.
- Compiling costs about 30 us per ARM instruction, as much as interpreting it about 5000 times, so only code that runs often is compiled.

**What this doesn't show:** an operating system. The prototype has one processor, one simple set of page tables, no interrupts and no process switches, which empty its tables. Vector code, which macOS uses a lot, was kept out of the test programs. So the lead over QEMU may be smaller or larger with a real macOS.

**For macOS 27:** another project measured 100 to 115 s to login with QEMU's emulator on a Ryzen 7. If the lead measured here holds, that is about 40 s; I'd plan with 30 to 60 s, against 13.5 s for macOS 26 now. After that, expect programs to run at about a third of the PC's speed per core. Graphics runs on the PC's GPU in both and isn't in these figures.

## Repeating it

In `tests/bench`, with Rust's targets `x86_64-apple-darwin` and `aarch64-unknown-none` installed:

```sh
cargo build --release
sh guest/build.sh
RWSM_ROOT=<copy of a runtime> target/release/baseline target/guest/macbench <results file> 5
target/release/doorbell            # "flood" leaves a process that only a restart of Windows removes
sh guest/build-arm.sh
sh guest/compare-arm.sh <qemu-system-aarch64.exe> 5
```
