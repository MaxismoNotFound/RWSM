# RWSM performance

## Xcode and iOS Simulator resources

- Xcode without Simulator: at least 8 GB host RAM, with about 4 GB allocated to macOS.
- iOS Simulator: at least 16 GB host RAM, with at least 8 GB allocated to macOS;
  6 or more vCPUs are recommended for the best experience.

Leave enough memory and CPU resources for Windows. Large projects and multiple
simulator devices may need more. SSD storage is recommended.

## Setup and platform differences

A complete initial setup on an SSD-equipped, hardware-accelerated x64 PC is
estimated at 40–60 minutes including the download, with substantial variation.

Windows on ARM64 uses Windows x64 emulation for RWSM and QEMU TCG software CPU
emulation for the x86-64 macOS guest. Setup and CPU-heavy workloads can be several
times slower. The x64 estimate above is not an ARM64 timing.
Physical AMD/ARM64 validation coverage remains limited; diagnostic reports help
identify platform-specific failures.
