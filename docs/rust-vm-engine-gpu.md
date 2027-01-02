# RWSM's own VM engine: how Apple's graphics driver talks

Found on 29 December 2026 for phase 4 of [the plan](rust-vm-engine-plan.md), with macOS 26.7.5 (driver `AppleParavirtGPU` 15.0.0). The device is in `src/rwsm-vm/src/gpu.rs`, the Mac programs' memory in `src/rwsm-vm/src/task.rs`, their commands in `src/rwsm-gpu/src/work.rs`, the shader translator and the renderer also in `src/rwsm-gpu`. macOS also needs RWSM's kernel extension, `src/rwsm-kext`.

**Sources:** the driver's `Info.plist`, the public interface description macOS ships with its ParavirtualizedGraphics framework (`.bridgesupport`), the driver's symbol names and messages, what Metal's own objects and classes tell about themselves in macOS (variables, method names and their types), and what the driver writes to a device that only logs. For the shaders also Apple's public Metal language description and the compiled shaders themselves, our own test shaders and macOS's, as LLVM shows them. That is bitcode, not machine code. Of the driver's machine code only the part that handles interrupts was read, with the user's permission, to find out which register means what (see "The device"). No code was copied, and nothing comes from QEMU or `reims-vgpu`.

## Result

The driver starts, agrees on a version, sets up its queues, makes a display and passes commands on. macOS registers `AppleParavirtAccelerator`, and WindowServer picks "Apple Paravirtual device" as its Metal GPU. With a real answer to "device info" WindowServer keeps running and sends its drawing: 8,000 commands in 29 s, most of them from 1,000 starts of a small Metal program, and none was lost. The engine follows each program's page table, finds its buffers, textures and shaders, and takes all drawing work apart. Every command from WindowServer's start, `macbench gpu` and about 255 small Metal cases has a name (see "The work"); an unknown one gives one line in the log. Every shader that macOS sent can be translated for Vulkan (see "Shaders").

The PC's GPU does the work (see "Renderer"). `macbench triangle`, a Metal program in macOS, draws two triangles with colours that change from corner to corner into a private texture, a managed one and a shared picture, and reads them back in every way a program can. All pixels match the ones it works out itself, on the RTX 4070 SUPER and on the UHD Graphics 770. macOS's desktop is drawn too (see "Display").

## The device

PCI `106b:eeee`, registers in BAR 0, one MSI interrupt. The driver looks for the MSI capability itself: with MSI-X alone, its cleanup crashes macOS.

| Register | Meaning |
|---|---|
| `0x1000` | 1: the queue is on |
| `0x1004`, `0x1010` | size of the queue's memory (64 KB) and where commands start in it (`0x1000`) |
| `0x1008`, `0x100c` | written by the driver up to here, read by the device up to here. Both only count up; the place is the rest after dividing by the size without the start, `0xf000` |
| `0x1018` | finished commands: a bit for each channel. The driver reads it after each interrupt, then looks at those channels' finished numbers and wakes who waits for them |
| `0x1014` | the same for displays: a bit for each display that has something to say |
| `0x102c` | not 0: something failed. The driver then handles a fault |
| `0x101c` | page with the other channels, from `0x400` on |
| `0x1020` | the driver has put commands into this channel |
| `0x1028` | a channel that didn't answer for 10 s. The driver then marks the commands it gave up as `0x1e`. The engine writes a line; it needs nothing else, because it looks at all channels by itself |
| `0x1030` | first page of the queue's memory. It starts with the number of the last finished command of each channel |
| `0x1034` | the driver writes its version, 6, and reads the version to use |
| `0x1200` | 0 is written at the start; unknown |
| `0x122c` | probably the number of displays |

A channel's entry has 20 bytes: written, read, unknown, its number, and a page that lists the pages of its commands: 16 for channels 1 and 2, 1 for channel 5, then zeros. Written and read only count up here too. Channels 1 to 4 come with the start (their names in the driver include Uploads, Downloads and Immediate), 5 with the display.

**The driver says nothing about a command that it adds before the device has read the one before it.** The device has to look at "written" again after each command, and only after it has written "read".

**That isn't enough.** On 30 December 2026 a command on channel 2 (408 bytes) stayed unread and unannounced, and macOS's screen stood still until the trial was ended. The likely reason: the driver writes the command and then reads "read" without a barrier between them, so a processor can still see the old value although the device has just found the channel empty. A device in the processor's own hypervisor can't add that barrier. So the engine looks at all channels once more 1 ms after the last announcement, and every 0.1 s when nothing comes (test `finds_commands_that_nobody_announced`).

A command is what it is, its length with this header, its number in the channel, and its content. The upper half of its first word is how many commands of other channels have to be done first; they stand before the content, 2 words each: channel, number. Drawing work comes so when what it needs is still under way (`0x10037`, only 1 was seen).

| Command | Channel | Content |
|---|---|---|
| `0x38` | 0 | new task: its number times 2, plus 1 for macOS's own task 0; 0; 4; the page that describes its page table (see "Memory") |
| `0x33` | 0 | where the task's objects are: task, page number in the task's memory, size in bytes. First 1 and `0x100000`; again when they need more room |
| `0x30` | 0 | new channel: number |
| `0x3a` | 0 | device info: 45, 512, page for the answer (see below) |
| `0x20` | 0 | end of a task: number |
| `0x37` | 1 | work for the GPU (see "The work") |
| `0x39` | 2 | memory was mapped: task, address (8 bytes), length (8 bytes), whole pages. The page table has it already |
| `0x22` | 2 | memory is about to be unmapped: the same content. The page table still has it, except when a program was killed: then it may already be gone. The PC has to be done with it before this command counts as finished |
| `0x25` | 2 | end of an object: task, object. Its description is still there. `0x22` for its memory follows |
| `0x28` | 2 | end of a state object: task, kind, 12, object. Kind `0x3ea` depth and stencil, `0x3eb` sampler, `0x3ed` shader function, `0x3ee` compute pipeline, `0x3ef` render pipeline, `0x3f1` fence. Buffers, textures and views use `0x25` |
| `0x36` | 2 | end of a shared picture: its object in task 0, 0 |
| `0x3b` | 2 | asks about a compute pipeline: task, object, 5 (the first field number the driver doesn't know, like the 45 in `0x3a`), 6 (not known, perhaps the room for the answer in pairs), address (2) for the answer (see "State objects") |
| `0x3c` | 2 | an object's memory is back: task, object. macOS takes the memory of objects that weren't used for some seconds (`0x35`, then `0x22`) and maps it again before their next use (`0x39`, then this) |
| `0x34` | 4 | the Mac has written to shared pictures: task, count, then object and `0x1000001` for each. Comes before the GPU's next use |
| `0x35` | 4 | the Mac needs what the GPU drew: task, count, objects. Their content has to be in the Mac's memory before this counts as finished. Comes when a program reads a shared picture, and before memory is taken away |
| `0x01` | 5 | the display's shared state: display, page |
| `0x1e` | any | a command that the driver has cancelled, for instance before macOS restarts. It only has to count as finished |

## Device info

The reply to `0x3a` is a list of pairs, a field's number and its value, 4 bytes each. Number 0 ends it. The command's 45 is the first number the driver doesn't know, 512 the room for the reply. The names are Apple's: Metal's object for the GPU (`AppleParavirtDevice`) describes its variables at run time, and `macbench device` prints them. Every number was checked with a value of its own.

| Number | Field | What we answer |
|---|---|---|
| 1 | `MSAASamples` | 4 |
| 2 | `D24S8Supported` |  |
| 3 | `MaxThreadsPerThreadgroupW` | 1024 |
| 4 | `MaxThreadsPerThreadgroupH` | 1024 |
| 5 | `MaxThreadsPerThreadgroupD` | 1024 |
| 6 | `MaxThreadgroupMemoryLength` | 32768 |
| 7 | `IsFramebufferReadSupported` |  |
| 8 | `IsRGB10A2GammaSupported` |  |
| 9 | `SupportsNativeHardwareFP16` |  |
| 10 | `DeserializerVersion` |  |
| 11 | `PrimtiveTypeSupport` |  |
| 12 | `SupportsMultiplaneTextures` |  |
| 13 | `LinearTextureAlignment` | 256 |
| 14 | `HeapBuffers` |  |
| 15 | `HeapBufferAlignment` |  |
| 16 | `HeapTextures` |  |
| 17 | `BufferFromIOSurface` |  |
| 18 | `MaxMetalShaderVersion` | `0x20002` |
| 19 | `SupportsSharedTextures` |  |
| 20 | `MaxVertexAmplificationCount` |  |
| 21 | `SupportsProgrammableSamplePositions` |  |
| 22 | `RasterizationRateLayerCount` |  |
| 23 | `TileShaders` |  |
| 24 | `ImageBlocks` |  |
| 25 | `RasterOrderGroups` |  |
| 26 | `MemoryOrderAtomics` |  |
| 27 | `LargeMRT` |  |
| 28 | `SupportFlags2023` |  |
| 29 | `MaxTotalComputeThreadsPerThreadgroup` | 1024 |
| 30 | `MaxComputeLocalMemorySizes` |  |
| 31 | `MaxComputeThreadgroupMemory` | 32768 |
| 32 | `MaxComputeThreadgroupMemoryAlignmentBytes` |  |
| 33 | `SupportFlags2024` |  |
| 34 | `GpuCoreCount` |  |
| 35 | `MaxTextureLayers` | 2048 |
| 36 | `MaxPredicatedNestingDepth` |  |
| 37 | `HostGPUFamilyClamped` |  |
| 38 | `ArgumentBuffersTier` |  |
| 39 | `ArgumentBuffersMaxSamplerCount` |  |
| 40 | `MinimumLinearTextureAlignment` | 256 |
| 41 | `SupportedTextureWriteRoundingModes` |  |
| 42 | `SupportFlags2025` |  |
| 43 | not used | |
| 44 | `HostGPUFamilies` |  |

- A field that isn't in the reply counts as not defined, and Metal reports the feature as missing.
- `MSAASamples` is the largest sample count: 4 gives 1, 2 and 4.
- `MaxMetalShaderVersion` is major times `0x10000` plus minor. Without it macOS takes 2.2. With major version 0 every program that uses Metal ended ("shaderVersionMajor >= 2"), and 3.0 became 2.7. So it is probably the version of the compiled shader format, not of the language.
- The flags: 28 is Apple5, dynamic attribute stride, multisample array textures. 33 is large user tasks, large kernel tasks, command buffer jump, range buffer, shared memory heap, argument buffers, SIMD reduction, bicubic filtering for 16-bit BC, SIMD shuffle and fill, conditional load and store, compressed texture writes, shared texture placement. 42 is indirect command buffers, argument buffers 2025, enhanced render ICBs. 44 is the families 5, 6, 7, 8, 9, 9b, 10, 11. Each from bit 0 on.
- With our answer Metal reports the families Mac1, Common1 and Common2.
- The values in the table are the most that are given. The engine lowers them to what the PC's GPU can (`info` in `gpu.rs`).
- `DeserializerVersion` 1, 6 and 100 were tried: macOS did nothing differently.

## Memory

Every program with a GPU has a task: its own addresses, a page table that leads from them to the Mac's memory, and a list of objects. Commands only name a task's addresses and objects. Proven on 29 December 2026: a Mac program filled a buffer with a pattern (`macbench buffer`), and the engine found it through its object and got the same sum over all of it (`0x690ab018`), in a small task and in one with 5,000 other buffers.

**Page table.** The page named by `0x38` starts with the table's first page and the number of levels, 3. Its word 6 is 4, not known. Each level is one page of 1,024 entries of 4 bytes, so an address has 12 + 3 x 10 bits. An entry is a page number; 0 means nothing is there. In the last level bit 31 means that the GPU may write to the page. Memory without it is valid and only for reading, about 1 in 20 of the ranges that WindowServer maps. The pages lie apart: a range has about one part for every 4 pages.

**Objects.** The heap from `0x33` starts with a list of 12 bytes for each object: its kind (1 byte), the length of its description (3 bytes) and the description's address in the task (8 bytes). Entry 0 is empty. The list takes 3/64 of the heap: 4,096 objects in 1 MB. With more, the driver makes a heap of 4 MB elsewhere, with everything in it, and sends `0x33` again. An object can exist before its memory is mapped: that comes with its first use.

| Kind | Object | Description, in words of 4 bytes |
|---|---|---|
| 1 | buffer | length (2 words, whole pages, not the length the program asked for), first page, 1 if the GPU has its own copy (Metal's private and managed storage) |
| 2, 3 | texture | length of its memory (2), first page, levels / slices (the lower half has flags too: `0x4000` cube, `0x8000` compressed), offset (2), length of one slice (2), 4 bytes: width, height, depth of a block and, highest, bytes per block; then for each level offset (2), length (2), bytes per line (2), width, height, depth; then the record. 3 is a texture on memory that starts at the offset, such as a tile of a larger picture |
| 4 | shared picture, in task 0 | length (2), first page, name of the format (`BGRA`), number of planes; then for each plane offset, width, height, and bytes per line in the lower 24 bits with bytes per pixel above. Most have one plane; a video (`444f`) has brightness and colours in two |
| 5 | texture on a shared picture | the picture's object in task 0 (2), then the record, then the plane. The texture can be smaller than the picture (CoreImage), and its texels larger (`0x7b`, 4 pixels of 4 bytes in one) |
| 6 | shader | address (2) and length of a `metallib` (it starts with `MTLB`), then the record |
| 7 | state | only the record: sampler, depth and stencil, pipeline, fence, view |
| 8 | texture on a buffer | only the record |

A record is what it is, its length in bytes, the object's own number, and its content: see "State objects". The pixel format is Metal's (`0x50`: BGRA8, `0x73`: RGBA16Float).

**Vulkan uses the Mac's memory in place** (`VK_EXT_external_memory_host`), because macOS doesn't say when a program writes into a shared buffer. A buffer is one range for the GPU but lies in single pages in the Mac's memory. So that memory is a section of Windows, and `Ram::window` in `mem.rs` puts a buffer's pages side by side a second time, which the GPU then gets. Measured without a running VM (`cache/hostmem`, local), data right in all sizes from 16 KB to 256 MB:

| | RTX 4070 SUPER | UHD Graphics 770 |
|---|---|---|
| 256 KB in single pages: put together, given to the GPU | 0.12 ms, 0.06 ms | 0.12 ms, 0.03 ms |
| 256 MB in runs of 4 pages | 30 ms, 8 ms | 30.5 ms, 0.9 ms |
| Copy to the GPU, back (16 MB and more) | 13 to 16, 5 to 8.4 GB/s | about 27, 20 to 28 GB/s |
| Windows at once | 20,000 without a failure | 20,000 without a failure |

**Large pictures are copied instead.** Each part of a window takes several calls of Windows, about 2 us at best, and all of macOS's drawing waits for the one thread that makes them. A new document of Icon Composer has shared pictures of 8224 x 8224 (528 MB, 131,000 parts); on the UHD Graphics 770 a single command then took 9.4 to 37.5 s, and macOS stood still. So a picture in more than 64 parts is copied to the GPU, and what the GPU drew is written back before its command counts as finished (test `copies_scattered_pictures`). Smaller ones still use a window.

shortcut: large shared buffers keep their window, because both sides may write to them at any time. 256 MB takes 0.1 to 1 s. Several times, with 4 GB for macOS and its memory full, making such a window took 2 to 34 s: Windows held a lock of the engine's memory while one of its own threads was busy. What starts that thread wasn't found, and it didn't come back in later runs.

**"Alloc size: 8298496 larger than provided buffer: 8294400"** is WindowServer cutting one picture of the whole screen into tiles of up to 1024 x 1024 that share its memory, when the login window connects. Apple's driver counts a tile's size as its offset plus whole lines, so in the last row it refuses every tile that isn't at the left edge. At 1920 x 1080 that is one tile, and WindowServer goes on. At 2560 x 1440 it is two; there WindowServer crashed 2 ms later in several starts, not in all, and macOS started it again after 6 s. The driver's calculation has no way around this, and no answer to "device info" that was tried changes it: fields 2, 7, 9 to 28, 33, 34, 36 to 38, 40 to 42 and 44, one or several at a time. So a start above 1920 x 1080 can take about 10 s longer.

## The work

`0x37` lists what the GPU uses and where the commands are. `src/rwsm-gpu/src/work.rs` takes it apart. Found with `macbench commands` (`tests/bench/guest/commands.rs`): about 255 cases, each makes one Metal call with unusual numbers, and the log is searched for them. "(2)" is a number of 8 bytes in 2 words; words have 4 bytes.

**Order:** task, number of objects used, number of pieces; 6 words for each object: its number, flags, 4 zeros; then address (2) and length (2) of each piece in the task's memory. Flag bit 0: the Mac has changed the object since its last use, so a copy on the PC is old. For a shared buffer it is only set at its first use. For a managed buffer it is the only sign that its content is new: without it the whole screen stayed black. Bit 8: the GPU writes to it. Bit 16: the Mac reads it afterwards, so its content has to be in the Mac's memory before the work counts as finished; this is Metal's `synchronizeResource`.

**Piece:** length, then a word with the pass in its lowest byte (0 render, 1 compute, 2 copy), 1 in the next byte if it continues the piece before, 1 in the third if more follow. A long pass is cut into pieces of at most `0x20000` bytes. State from earlier pieces stays valid. Then commands: what, length with these two words, content. An empty pass is a piece without commands.

Where a field has 16 bits, use only those 16: in `0x1a` the unused upper halves held garbage.

### Start of a render pass, `0x1a`

146 words: depth (words 0 to 9), stencil (10 to 18), 8 colour targets of 15 words (from 19), visibility buffer (139), layers (140, 2), width (142, 2), height (144, 2). A target:

| Word | Content |
|---|---|
| 0, 1 | texture, texture to resolve into; 0 is none |
| 2 | level, slice in the upper half |
| 3 | depth plane; resolve level in the upper half |
| 4 | resolve slice; resolve plane in the upper half |
| 5 | load (0 don't care, 1 load, 2 clear); store in the upper half (0 don't care, 1 store, 2 resolve, 3 both, 4 told later) |
| 6 | store options, 16 bits |
| 7 on | what to clear to. Colour: 4 numbers of 8 bytes. Depth: 1 of 8 bytes, then the resolve filter in word 9. Stencil: 1 word, then the filter in word 8 |

A colour target that isn't used has texture 0, store 1 and a clear alpha of 1.

### Draws

*Kind* is Metal's primitive type. *Type* is 0 for 16-bit indices and 1 for 32-bit. `a / b` means a in the lower half of a word, b in the upper. The driver takes the short form when all numbers fit.

| Command | Content |
|---|---|
| `0x00` | kind, start (2), count (2) |
| `0x01` | kind, start / count |
| `0x02` | start (2), count (2), instances (2), kind |
| `0x03` | start / count, instances / kind |
| `0x04` | start (2), count (2), instances (2), first instance (2), kind |
| `0x05` | start / count, instances / first instance, kind |
| `0x06` | indexed: kind / type, index buffer, count (2), offset (2) |
| `0x07` | indexed: kind / type, index buffer, count / offset |
| `0x08` | as `0x06`, then instances (2) |
| `0x09` | as `0x07`, then instances in the lower half; the upper half is garbage (`0xffff0001`, `0x2000002`) |
| `0x0a` | indexed: kind / type, index buffer, offset (2), count (2), instances (2), number added to each index (2, signed), first instance (2) |
| `0x0b` | indexed: kind / type, index buffer, offset / count, instances / number added to each index (signed), first instance |
| `0x0c` | patches, 12 words: start (2), count (2), patch index buffer, its offset (2), instances (2), first instance (2), control points |
| `0x0c` | indexed patches, 15 words: the same with control index buffer and its offset (2) before the instances. Only the length tells them apart; `0x0e` never came |
| `0x0d` | patches: start / count, patch index buffer, offset / instances, first instance / control points |
| `0x0f` | indexed patches, packed without gaps: start 16 bits, count 16, patch index buffer 32, offset 16, control index buffer 32, offset 16, instances 16, first instance 16, control points 16 |
| `0x10` | numbers in a buffer: offset (2), buffer, kind |
| `0x11` | indexed, numbers in a buffer: kind / type, index buffer, buffer, index offset (2), offset (2) |
| `0x12` | patches, numbers in a buffer: patch index buffer, buffer, patch index offset (2), offset (2), control points |
| `0x13` | indexed patches, numbers in a buffer: patch index buffer, control index buffer, buffer, their three offsets (2 each), control points |

### Render state

Numbers of a setting are Metal's own. Settings that are one choice have a second word that was always 0.

| Command | Content |
|---|---|
| `0x74` | render pipeline |
| `0x68` | depth and stencil state |
| `0x65` | blend colour: 4 floats |
| `0x6b`, `0x6d`, `0x73`, `0x7c` | cull mode, depth clip mode, front winding, fill mode |
| `0x6c` | depth bias, slope, clamp: floats |
| `0x77` | stencil reference: front, back |
| `0x75`, `0x76` | scissor: x, y, width, height (2 each); several: count (2), then each |
| `0x82`, `0x83` | viewport: x, y, width, height, near, far, 8 bytes each with a fraction; several: count (2), then each |
| `0x84` | visibility: offset (2), mode (2) |
| `0x88` | line width: float |
| `0x66`, `0x69`, `0x78` | store action told later for colour (action, slot), depth, stencil |
| `0x7a`, `0x7b` | patch factors: buffer, offset (2), bytes per instance (2); their scale: float |
| `0x6e`, `0x7d` | fragment buffers, vertex buffers: first slot, count, then object and offset (2) for each; object 0 empties the slot |
| `0x6f`, `0x7e` | only a new offset: slot, offset (2) |
| `0x70`, `0x7f` | samplers: first slot, count, objects |
| `0x71`, `0x80` | samplers with levels: first slot, count, then object, lowest and highest level (floats) for each |
| `0x72`, `0x81` | textures: first slot, count, objects |
| `0x16` | barrier for objects: count, after / before (stages), objects |
| `0x17` | barrier: what for in the lowest byte, stages after in the third, before in the fourth |
| `0x18`, `0x19` | signal a fence, wait for one: fence, stages |
| `0x85` | texture barrier, no content |
| `0x87`, `0x89` | uses objects that no slot names: count, usage (`0x89`: usage / stages), objects |

`setBytes` puts the bytes into a buffer of Metal's own and binds that with `0x6e`, `0x7d` or `0xcb`.

### Compute

| Command | Content |
|---|---|
| `0xd0` | pipeline |
| `0xc8` | run: groups (3 x 2), threads in each group (3 x 2) |
| `0xc9` | numbers in a buffer: threads in each group (3 x 2), offset (2), buffer |
| `0xca` | run: threads in all (3 x 2), threads in each group (3 x 2) |
| `0xcb`, `0xcc`, `0xcd`, `0xce`, `0xcf` | buffers, samplers, samplers with levels, textures, new offset of a buffer: as for the render pass |
| `0xd1`, `0xd2` | stage-in region: size (3 x 2), origin (3 x 2); from a buffer: buffer, offset (2) |
| `0xd3` | group memory: length (2), slot |
| `0xd4`, `0xd5` | signal a fence, wait for one |
| `0xd6`, `0xd7` | barrier for objects: count, objects; barrier: what for |

An encoder that may run its commands at the same time looks like any other: macOS doesn't tell, so run them in order.

### Copies

Sizes and origins are 3 numbers (2 words each), *place* is slice / level.

| Command | Content |
|---|---|
| `0x12c` | buffer to texture: buffer, texture, offset (2), bytes per line (2), bytes per picture (2), size, origin, place, options |
| `0x12d` | buffer to buffer: from, to, offset in the first (2), in the second (2), length (2) |
| `0x12e` | texture to buffer: texture, buffer, origin, size, offset (2), bytes per line (2), bytes per picture (2), place, options |
| `0x12f` | texture to texture: from, to, origin, size, origin in the second, place, place in the second |
| `0x13e` | whole slices: from, to, place, place in the second, slices / levels |
| `0x132` | fill a buffer: buffer, offset (2), length (2), value of the bytes |
| `0x133` | make the mipmaps: texture |
| `0x134`, `0x135` | make a texture ready for the processor, for the GPU: texture. `0x136`, `0x137`: the same for one place: texture, place |
| `0x13c`, `0x13d` | signal a fence, wait for one |

### What sends nothing

- `MTLEvent` and shared events: macOS orders the work itself. Debug groups and signposts. A purgeable state. Passes encoded in parallel arrive as one normal pass.
- `synchronizeResource` is no command but a flag of the object, see "The work". `fillTexture` and filling with a pattern of 4 bytes: the call is accepted and nothing comes. See the next point for the likely reason.
- Metal's GPU object has a second list of what the device can do, `_features`, apart from "device info". In it `supportsBlitEncoderSPI`, `supportsComputePassDescriptorDispatchType`, `metalHeaps`, `supportsSwizzledTextures` and `supportsIndirectCommandBuffers` are off, which fits the missing commands. Where macOS takes this list from isn't known; the version in `0x1034` and "device info" are the first to try.
- macOS refuses with today's device info: arrays of 2D multisample textures, swizzled views, heaps, indirect command buffers, a render pass without a target. Tile shaders and vertex amplification aren't offered either, so their commands aren't known.

### State objects

Records (see "Memory") by what they are:

| What | Record's content after its number |
|---|---|
| 1 texture | word 0: bits 0 to 3 Metal's texture type, bit 4 only for the screen, bit 6 may be stored in the GPU's own order, bits 8 to 15 usage, upper half pixel format; width, height, depth; levels / samples; array length / resource options; 2 zeros |
| 8 view | texture, format / type, first level (2), levels (2), first slice (2), slices (2) |
| 9 texture on a buffer | buffer, offset (2), bytes per line (2), then as a texture |
| `0xc` texture on a shared picture | as a texture; the picture's object in task 0 stands before the record |
| 3 sampler | word 0: bits 0 to 1 min filter, 2 to 3 mag filter, 4 averages levels, 5 to 7 compare, 8 to 11, 12 to 15 and 16 to 19 address modes S, T and R, 20 to 21 border colour, 24 to 25 mip filter, 26 to 30 anisotropy, 31 normalized; word 1: 1 for use in argument buffers; lowest and highest level (floats); 2 zeros |
| 4 depth and stencil | word 0: bits 0 to 2 compare, 3 writes depth, 4 and 5 always set; then for front and back: compare, fails, depth fails, passes (3 bits each from bit 0), read mask, write mask |
| `0xb` compute pipeline, `0xe` render pipeline | length in bytes, then a structure (below) |
| `0xd` fence | nothing more |
| `0xf` shader function | belongs to an object of kind 6 |

A pipeline's structure starts with its length in bytes (4 bytes, not counted in the offsets). Then come the number of fields (1 byte) and the fields: number (1 byte), size (1 byte, always 4), value (4 bytes). For strings and lists the value is the offset from the structure's start, which is the byte with the number of fields. A list is a count, then offsets from the list's start to its entries, each a structure again, without the length. The list of buffers has one entry for each attribute, so the same buffer can come several times. Entries start at multiples of 4. Fields with the default value are left out.

| Render pipeline | Field |
|---|---|
| 0, 1, 2 | name, vertex function, fragment function |
| 3 | vertex layout: list 0 attributes (0 slot, 1 format, 2 offset, 3 buffer), list 1 buffers (0 slot, 1 step function, 2 step rate, 3 bytes per step) |
| 4, 5, 6 | samples, alpha to coverage, alpha to one |
| 8 | colour targets: 0 slot, 1 format, 2 blends, 3 and 4 source and target factor of the colour, 5 its operation, 6, 7 and 8 the same for alpha, 9 write mask |
| 9, `0xa` | depth format, stencil format |
| `0xb`, `0xc`, `0xd` | topology, how patches are divided, largest patch factor |
| `0x15`, `0x16` | vertex and fragment buffers: 0 slot, 1 may change |
| `0x19` | for indirect commands |

A compute pipeline's field 0 is its function. Function constants don't arrive: macOS makes a `metallib` of its own for each set of values.

**`0x3b`, asked for each new compute pipeline.** The answer has the form of "device info": 1 most threads in a group, 3 threads that run together, 4 group memory that the shader itself needs. Tested with values of their own. Without the answer Metal reports 0 for them. The engine answers with the GPU's limits and the shader's own need.

## Shaders

`src/rwsm-gpu` turns a shader as macOS sends it into SPIR-V for Vulkan 1.3. `translate` does one shader, `cache::translate` keeps the result on disk; the file's name comes from the shader and the translator's source.

**What arrives.** One `metallib` for each function. It starts with `MTLB`; the file's length stands at `0x10`, the start of the function list at `0x18`, the start of the bitcode at `0x48`, each 8 bytes. The list is a count, then for each function its length and tags: 4 letters, a length of 2 bytes, the content. `NAME`, `OFFT` (three offsets, the third is the bitcode's), `MDSZ` (its size), `ENDT` ends it.

**The old container of phase 0 didn't come.** `macbench` was marked as built with SDK none, 10.11 to 10.15, 11, 12, 13, 14 and 26, and the test shaders were also compiled for Metal 2.2, 2.4, 3.0, 3.2 and 4.0. The container was always the one above, for `air64-apple-macosx10.15.0`, with typed pointers. Only the version of format and language differs: Metal 1.1, 1.2, 2.0 or 2.1 when the SDK mark is so old that Metal chooses such a language, 2.2 for everything newer: macOS rewrites newer shaders for this GPU. That goes together with the missing `MaxMetalShaderVersion` (see "Device info"); a higher one would probably bring newer formats. An app that brings its own compiled `metallib` wasn't tried.

**The content** is Apple's AIR: LLVM bitcode with functions named `air.*` for what Metal adds. Address spaces: 1 `device` and textures, 2 `constant`, samplers and argument buffers, 3 `threadgroup`, 0 a thread's own memory. The notes `air.vertex`, `air.fragment` and `air.kernel` name the function, its results and its arguments with their slots. What a vertex shader hands on is matched with the fragment shader by name, so the fragment shader is translated with the vertex shader's list.

**Samplers written in a shader** are 64 bits:

| Bits | Meaning |
|---|---|
| 0-2, 3-5, 6-8 | address for s, t, r: 0 clamp to zero or border, 1 clamp to edge, 2 repeat, 3 mirrored repeat |
| 9-10, 11-12 | filter for enlarging, for shrinking: 1 linear |
| 13-14 | levels: 0 none, 1 nearest, 2 linear |
| 15 | coordinates in pixels |
| 16-19 | compare: 1 less, 2 less or equal, 3 greater, 4 greater or equal, 5 equal, 6 not equal, 7 always, 8 never |
| 20-23 | anisotropy minus 1 |
| 24-39, 40-55 | lowest and highest level, as `half`; `0x7bff` is no limit |
| 56-57 | border: 0 transparent, 1 black, 2 white |
| 63 | always 1 |

**What the renderer has to give a shader** (`Shader` in `translate.rs` has the list):

- Descriptor set 0 for vertex and compute, 1 for fragment, numbered as in `Shader::bindings`. One entry is a table of 336 bytes with the addresses of all buffers: buffers are reached by address, not by descriptor. Nothing checks those addresses against the buffer's size.
- Set 2 for textures and samplers in argument buffers: binding 0 sampled, 1 written, 2 samplers. The 64 bits in the argument buffer are taken as a place in those lists. What macOS really writes there isn't known, so the renderer refuses such shaders for now. Of the captured ones 33 use it: 14 are our own test shader, the rest are CoreImage's and a few others.
- Compute: specialization constants 0 to 2 are the size of a group, 3 + n the length of group memory n.
- Metal's Y points up: use a viewport with negative height.
- The PC's GPU needs `bufferDeviceAddress` and 8, 16 and 64-bit integers and 16-bit floats in shaders.

A texture or sampler that a shader puts into a struct or into its own memory and takes out again (CoreImage, RenderBox) is used directly, because SPIR-V can't store one (`take_apart` and `from_rooms` in `flat.rs`).

**Refused, with a line that says what:** tessellation, vertex input structures in kernels, lists of textures, reading the pixel that is drawn over, atomics on textures, adding floats atomically, `quad_*` functions, reading single points of cubes, writing into smaller levels, vectors of more than 4 parts, ray tracing, function tables.

**Tested:** all compiled shaders captured on 29 December, WindowServer's among them (1,705 files, 233 different), are translated and accepted by `spirv-val`. 28 test functions of our own are stored in `src/rwsm-gpu/tests/shaders`. `tests/run.rs` runs 23 of them, and `macbench gpu`'s vertex, fragment and compute shader also as Metal 1.1, on the RTX 4070 SUPER and the UHD Graphics 770, and all results agree with the ones worked out on the processor; Vulkan's validation layer has nothing to say. Of the other 5 (`samplers`, `more_samplers`, `more_textures`, `samples`, `dots`) the results aren't compared. That covers multisample, cube array and 1D textures, sampler border colours, sample masks and point sizes. macOS's own `metallib` files, which don't reach the device in that form, were a second test: 2,473 of their functions translate and are valid, the rest uses what is refused above or newer AIR functions.

Found by running them: Vulkan leaves the signed remainder (`OpSRem`) open for negative numbers, and NVIDIA's result differs from Metal's; the translator uses the division instead.

## Renderer

In `src/rwsm-gpu/src`: `render` (what the engine calls, memory, textures), `draw` (passes, draws, compute), `copy`, `pipeline`, `state` (macOS's objects), `formats`, `vulkan`. The engine is behind the trait `Mac`, so the tests run it with a made-up Mac.

**Threads.** A processor of the Mac only wakes the engine. One thread takes the commands in the order in which they come and gives them to the GPU, a second one waits for the GPU and then tells macOS what is finished, in order for each channel. Giving a list of commands to the GPU takes longer than most pieces of work do, and a picture with glass has over 100 pieces. So up to 32 go into one list, which is sent at the latest when no command is left, or after the piece that ends more than 150 us after the first began (`TOGETHER` in `render.rs`). Four more compile pipelines: `0x39` and `0x28` are the moments to look for new ones, before their first draw. A pipeline can be in the list a moment before its shader's memory is mapped; then it is looked at again.

**What is needed:** Vulkan 1.3, `VK_EXT_external_memory_host` with pages of 4 KB, addresses of buffers, small and large integers, 16-bit floats, counting semaphores, passes without objects. A GPU that lacks something is refused with a line that names it, and so is an older driver. The fastest kind of GPU is taken. When none is good enough, the engine ends at once with a line for the service, which goes on with compatible graphics (see "In RWSM").

**Decisions**

| Matter | Decision |
|---|---|
| Shared buffers | in place. Pages that are only for reading are copied, so that the GPU can't write to them |
| Managed buffers | on the GPU; the whole buffer is copied when flag bit 0 or 16 says so |
| Private buffers and textures | only in the GPU's memory, cleared when made |
| Managed textures and shared pictures | on the GPU, copied from the Mac when it has changed them and back when it asks (`0x35`, flag bit 16) |
| Shared picture used in several sizes, planes or texel sizes | one image for each; what was drawn in one comes to the others of its plane through the Mac's memory |
| Depth with stencil, multisample textures | never copied to the Mac |
| Y direction | viewport with negative height, so front and back stay as in Metal |
| Order of work | everything in one queue, with a full barrier between passes |
| Wrong objects or sizes | the command is left out, with one line in the log for each different text. Vulkan never sees what isn't inside its buffer or texture |
| Indices and corners outside of their buffer | read as zeros (`robustBufferAccess2`). Without it, wrong indices from a program ended the GPU's driver |
| Addresses in shaders | not checked. A broken shader can end the GPU's driver, and a Mac program could read another's memory on the GPU. It can't reach other Windows programs |
| Lost GPU | seen with a shader that never ends, UHD Graphics 770: Vulkan was back 0.1 s later, but macOS's picture stayed broken, so the service restarts macOS. Reported with the address and buffer where it went wrong, if the driver tells; then Vulkan starts again. What only the GPU had is gone, the rest comes from the Mac's memory |
| A GPU without a stencil format | gets stencils from a format with depth and stencil (UHD Graphics 770) |

**Refused so far:** argument buffers, more than one viewport, tessellation, what the shader translator refuses, and formats that the GPU doesn't have.

**A trap:** a draw can find its object gone: macOS clears a released object from its list while work that uses it still waits. `object <n> of task <n> isn't there` in the log means this. It happened a few times while macOS wasn't woken for finished commands (see below), and not in the runs since. If it comes back under load, the descriptions have to be kept when a command is taken.

**Tested:** `tests/render.rs` draws, copies and computes on every GPU of the PC with Vulkan's validation layer, sends about 4,000 broken orders and loses the GPU on purpose. In macOS, on both GPUs: `macbench triangle` and all 255 cases of `macbench commands` (there only that they run; the refusals are the ones above and cases that are wrong on purpose, such as a shader that wants other textures). `macbench triangle` also fills textures with levels, slices, cubes, depth, BC1 and BC7 and gets the same bytes back.

**Speed** (`macbench gpu`, 29 December 2026, one run each, in a trial):

| | Phase 0, QEMU | RTX 4070 SUPER | UHD Graphics 770 |
|---|---|---|---|
| Shaders and pipelines from source | 473 ms (107 in a trial) | 376 ms | 192 ms |
| Round trip | 186 us | 184 us | 304 us |
| Compute | 5789 GFLOPS | 5693 | 2161 (more than this GPU should have, so its driver probably leaves work out) |
| Upload | 15.4 GB/s (8.6 in a trial) | 13.6 | 20.8 |
| 1080p with 10,000 squares, in 1 draw and in 2000 | 921 and 736 frames/s | 1043 and 715 | 70 and 67 |

**The register for finished commands matters.** Until the renderer, the engine set `0x1014`, the displays' register. Nobody noticed, because every command was finished before the driver looked. With real work all waits then lasted until macOS's own timers ran out: 1 s in the driver, 0.1 s in programs.

## Display

macOS 26.7.5's desktop is drawn by the PC's GPU: menu bar, wallpaper, Finder and its icons, System Settings, Calculator, notifications, pointer. Seen on both GPUs in a trial, and only with the added answer below. None of `reims-vgpu`'s kernel extensions is needed: with them taken out of the start image the desktop is the same.

Display n uses channel 5 + n and bit n of register `0x1014`. Command 1 gives the number of a 4 KB page that both sides share:

| Offset | Content |
|---|---|
| 0, 4 | serial number; name, up to 13 characters |
| `0x12` | the display's number; a wrong one makes macOS panic |
| `0x14`, `0x16` | width and height in mm |
| `0x18`, `0x1a` | largest pointer picture; 0: macOS draws the pointer into the picture |
| `0x1c` | not 0: pictures come as command 7, with gamma; 0: command 6 |
| `0x20` | how the pointer is told: bit 0 visible, bit 1 position |
| `0x2c` to `0x48` | 8 floats: colour primaries and white point, written by the driver |
| `0x4c`, `0x4e`, `0x50` | origin, scale |
| `0x100` | events: 1 vertical sync, 4 online or new sizes, 8 offline; then the bit in `0x1014` and an interrupt |
| `0x104` | the events that the driver wants |
| `0x200`, `0x208`, `0x210` | number of this configuration, number of sizes, then width, height (2 bytes each) and Hz as 16.16 |
| `0xe00`, `0xe04` | pointer's position, visible |

| Channel 5 | Content |
|---|---|
| 1, 2 | display and page; display and the configuration's number |
| 4, 5 | pointer picture; pointer visible |
| 6 | display, picture, task |
| 7 | display, task, picture, gamma table's address and length, entries, sum. Address 0: unchanged |

The picture is a shared picture of task 0, three in turn. The GPU compares it with the one before in its own memory, then copies only the pieces of 64 pixels that differ into the memory that the service shows, with a mark for each page of 4 KB (`rwsm-gpu/src/screen.rs`); the service then reads only those pages. Comparing and writing in one step, pixel by pixel, kept the RTX busy for 4 ms of each picture when a window moved on the large desktop.

**Refresh rate:** at each start the service writes the rate of Windows' main screen into `vm.toml` (`[display] refresh_rate`, 60 without it). The engine allows 30 to 500; 60 and 180 were tried, and macOS takes them at once, from the Hz field above and the vertical sync event sent as often. Compatible graphics stay at 60. A change of Windows' rate counts from the next start.

**Large desktop for app windows:** on a graphics card (not on graphics built into the processor) the page above offers a second size, 4096x4080 (`[display] app_desktop` in `vm.toml`, written by the service when the resolution is below 3840x2160). macOS starts at the usual size; `window-reporter.js` changes to the large one for app windows and back for Mac mode and Setup Assistant. The size in mm belongs to the larger one, or macOS would choose HiDPI. The service drags windows off each other there (`separate` in `streamer/place.rs`), so that each one is whole in the picture and keeps drawing while another covers it on Windows, and copies only the pieces that changed (`copy_changed` in `capture.rs`). Windows that find no room are shown as on the usual desktop, with the covered parts kept from before.

**Gamma:** macOS 26 sends no table, also not when a program sets one with `CGSetDisplayTransferByFormula`, which reports success. So the engine applies none. If one ever comes, the log says so.

**Sizes:** the size comes from `vm.toml` at the start, as with the plain screen. 1920 x 1080 and 2560 x 1440 were seen. Sizes change only with a new start, and 2x wasn't tried.

**A sleeping GPU.** After a little more than 200 ms without work the UHD Graphics 770 falls asleep, and the next work then takes 0.43 s instead of 1 ms. Someone who types hits this at every second letter. So the engine gives the GPU empty work every 100 ms, until 5 s after macOS's last command. The first picture after a longer rest is still late.

**Key to pixel** in TextEdit (`gate keys`, 100 keys, 30 December 2026):

| | Median | Without an answer in 0.3 s |
|---|---|---|
| Plain screen, GPU off | 20.4 ms | 5 |
| UHD Graphics 770, 13 runs | 15.2 to 17.3 ms | 1 in one run, else 0 |
| RTX 4070 SUPER, 4 runs | 15.9 to 16.4 ms | 0 |
| RTX 4070 SUPER, while a game used 95 % of it | 111 ms | 0 |

One more run on the UHD, with that game running, had 21.0 ms. In Calculator, through RWSM's app window, it is 33 ms instead of 79 to 89 with the plain screen.

**A gap in Apple's driver.** On Intel it doesn't answer Metal's `targetDeviceArchitecture`. Metal then ends each program that opens a binary archive, among them macOS 26's icon service and Spotlight, and Dock waits for the icon service. No answer of the device changes that. RWSM's own kernel extension adds the answer: see "The added answer". An add-on in `/Library/GPUBundles` was tried first and isn't enough: it needs System Integrity Protection's file part off, and Finder, Safari, Maps and WebKit refuse it even then.

Sources: the display parts of the driver's machine code, and how it counts a tile's size; of its Metal bundle the list of methods and the start of the device; run-time class lists of Metal, RenderBox, IconRendering and IconServices; what a test program asks Metal and the registry; trials.

## The added answer

`src/rwsm-kext` is a small kernel extension, `RwsmGraphics.kext`, that OpenCore loads. System Integrity Protection stays on. RWSM puts it into the start image (see "In RWSM"). Tried on trial disks with macOS 26.7.5 (25G450).

**What it does, plainly:** it changes 124 bytes of one of Apple's system files, the Metal driver for virtual Macs, in memory and after macOS has checked the file's signature. The file on the disk stays as it is. No other file is touched.

**The change** (`patch.rs`; places are in the Intel part, which starts at `0x4000` in the file):

| Place | Before | After |
|---|---|---|
| `0x1cd40`, an entry of the method list of `AppleParavirtDevice` | `supportsFunctionPointersFromRender` | `targetDeviceArchitecture`, types `@16@0:8`, code at `0x40330` |
| `0x40330` and `0x40380`, unused | zeros | the method, and the name `MTLTargetDeviceArchitecture` |
| `0x538f3`, the name of an import | `_objc_enumerationMutation` | `_objc_getClass` |

- The method makes one `MTLTargetDeviceArchitecture`, keeps it in 8 unused bytes of the driver's data (`0x52ff8`) and always gives the same one, also to eight threads at once.
- The class above answers `supportsFunctionPointersFromRender` too, with the same "no" (asked in macOS), so nothing is lost. `supportsOpenGL` would not do: the class above doesn't have it. `supportsBinaryArchives`, `supportsArgumentBuffers` and `supportsResourceHeaps` would not do either: the class above says yes.
- `objc_enumerationMutation` is only called when a program changes a list while it goes through it, a programming error that normally ends the program.
- The Objective-C runtime finds the entry although the list isn't in any order.

**How it gets there** (`kext.rs`, `kernel.rs`):

- The kernel compares each page of a program with its signature when the page comes from the disk: `cs_validate_page(vnode, pager, offset, page, &valid, &tainted, &nx)`. All its calls are in the kernel's own code, three in this one, as `call` instructions. The extension finds the function by its name in the kernel's symbols and changes the distance in those calls, so that they reach the extension. It calls the real function first and only touches pages that this one found valid.
- The page is recognized by its place in the file and then by the file's signature: identifier `com.apple.driver.AppleParavirtGPUMetal` and the hash of the whole file (`c6acb74c...`). So all pages belong to the version that the table was made for, or none is changed.
- The kernel's symbols are only in memory with the boot argument `keepsyms=1`, which RWSM's start image has. The extension looks for it first.
- It is ready 2.06 s after the start, 0.2 s before macOS starts its first program (`launchd`), so no page is in memory before it. After `purge`, which empties the memory of files, the answer was still there; whether these very pages had left it was not checked.

**When macOS's memory is short** it drops pages of the driver and reads them again later. Until 0.3.0 each new program that uses Metal could then end with SIGBUS. Two checks refused the changed pages:

- The driver's file is compressed, and macOS checks such a file in blocks of 16 KB when it reads a part again (`decmpfs_pagein_compressed` in XNU). Pages of the block that are still in memory stay as they are and are checked with the rest, so a changed page made the block fail each time, until it left the memory itself. Keeping only the changed pages in memory would make that permanent.
- Reading the block also makes the kernel compare the changed page with the signature once more (`cs_validate_page`), which ended the program with SIGKILL.

The extension keeps Apple's bytes from under its changes. When one of these checks refuses pages of this driver, it repeats the check with a copy that has Apple's bytes back in the places of the changes; everything else is checked as it is. For the first check it stands in the list of functions of macOS's file system, before `vnop_verify`; where that list is, it reads from the kernel's own `VNOP_VERIFY`. If that isn't as expected it leaves this part out and says so. Tried with 26.7.5 and 4 GB, with the changed pages in memory and their neighbours dropped with `msync(MS_INVALIDATE)`: on the UHD Graphics 770 8 of 8 programs ended before, 52 of 52 ran after, 44 of them with macOS using swap; on the RTX 4070 SUPER 28 of 28 ran after.

**With it**, on both GPUs, with System Integrity Protection on and no add-on: Dock, icon service and Spotlight run; Finder, Safari, Maps, WebKit's GPU process and all others that were looked at load Apple's own driver, none refuses it; `gate parts`, `windows` and `keys` pass, key to pixel 15.7 and 16.4 ms on the RTX 4070 SUPER, 15.8 ms on the UHD Graphics 770, no key unanswered.

**When it doesn't fit**, it changes nothing and macOS starts: tried with a wrong hash. Icons, Dock and Spotlight then don't work, as without it. The places are fixed numbers for one version of the file. For another version RWSM looks for them itself, see the next paragraphs.

**A driver that isn't in `VERSIONS`** (`src/rwsm-runtime/src/metal.rs`). The extension has one spare, empty entry. When the engine's log says that the driver isn't known, the service copies the file out of macOS over SSH, looks for the places, writes the entry to `runtime\config\metal-driver`, puts it into the extension in the start image and restarts macOS once. It finds:

- the class and its method list through the Objective-C lists of the file, and a method to give up, which the class above has as well with the same answer;
- unused room behind the code, on one page, for the method and the names, and 8 unused bytes in the data;
- the import to rename and its place in the table, and the call that makes the object. A file whose class already has the method gets an entry that changes nothing.

If something isn't exactly as expected, the search gives a reason and no entry. For 26.7.5 it finds the places that were worked out by hand, all of them. 40,000 damaged or shortened files gave an error or an entry, never a crash. **Another version of Apple's file wasn't there to try it on.** What a new version changes in how the driver talks to the device is a different question, which this doesn't answer.

**Check and way back.** With a self-made entry the service asks Metal in macOS at each start whether the answer comes. If not, or when nothing was found, macOS gets compatible graphics and RWSM's window says why. It tries the GPU again by itself when RWSM's or macOS's version is another one, as soon as no Mac app is open. Tried in trials: with the extension and the service both not knowing the driver, macOS was back with a working Dock after one restart; an entry that changes nothing led to compatible graphics; a pretended update of RWSM led back to the GPU.

**Its messages** start with `RWSM graphics:`: `ready, 3 calls`, then `Apple's driver now answers ...` or `... is another version than RWSM knows; nothing changed`, or that `keepsyms=1` is missing or the kernel isn't as expected. They are in the kernel's message buffer (`sudo dmesg`), which is full again after a few seconds, and on the serial port with the boot argument `serial=1`, so in the engine's log. `log show` can't show them: it says `compose failure`, because macOS doesn't know an extension that OpenCore brought.

It also writes 1 (known), 2 (not known) or 3 (kernel not as expected) to port `0x5257`, and the engine puts a line into its log.

**A side effect:** while the changed pages are in memory, a program that reads the file gets them too. `codesign -v` on Apple's bundle then says "invalid signature". Nothing in the trials minded. Not tried: an update of macOS, which may read the old file.

**Building it on Windows:** `cargo run -p rwsm-kext -- <folder>`, with the Rust target `x86_64-apple-darwin`. Rust's linker makes a library, and `main.rs` turns it into a kernel extension: file type `MH_KEXT_BUNDLE`, `kmod_info`, and the lists of addresses to move and of imports (`IOLog`, `PE_parse_boot_argn`). Its header needs the flag `MH_DYLDLINK`: without it OpenCore puts the extension into the kernel without linking it, and macOS panics when it lists its extensions (`OSKext::copyInfo`). The code uses no floating point registers. Rust warns that it will refuse the options for that one day.

Sources: XNU's published source, version 12377.121.6, for `cs_validate_page`, its caller, the signature functions, `kmod_info` and `keepsyms` (macOS runs 12377.161.15, whose source isn't published); the names in macOS's kernel file and a search in it for the calls, without disassembling it; OpenCorePkg's source (BSD) for how it links; Apple's `mach-o/loader.h` and `mach-o/fixup-chains.h`; the layout of classes and method lists in Apple's published `objc4`; the driver's Metal bundle. No code was copied, neither Lilu nor `reims-vgpu` was opened.

## In RWSM

- **Start image:** `RwsmGraphics.kext` (from `runtime\rwsm-kext`) goes in, and the three of `reims-vgpu` that RWSM up to 0.2.9 put there go out, before the start of an existing Mac as well. The changed image is a new file that is read again before it is used; the one before stays as `opencore.old.img`.
- **Graphics setting:** `graphics = "reims-vgpu"` in `vm.toml` means the GPU, `"vmware-svga"` compatible graphics: a plain screen, no extension.
- **Release:** `build-release.ps1` builds the extension into `runtime\rwsm-kext`.

| What goes wrong | The log says | RWSM does |
|---|---|---|
| no Vulkan | `the GPU can't be used: this PC has no Vulkan driver` | compatible graphics, at once |
| GPU or its driver too old | `... no GPU in this PC can do what macOS needs`, and before it what is missing | compatible graphics, at once |
| the GPU was lost | `gpu: the GPU was lost: ...` | restarts macOS, after repeated losses compatible graphics |
| the GPU's driver crashed | `the GPU's driver crashed: <file>` | compatible graphics during setup after the second time; later the window offers a restart |
| Metal driver not known | `gpu: macOS's Metal driver isn't one that RWSM knows` | see "The added answer" |

Compatible graphics: Finder with icons, Safari, WebKit, Maps and Spotlight work, without GPU acceleration. Everything on the screen has twice the size at 1920 x 1080.

## Next

Safari, Apple's apps and 3D apps, and what a real argument buffer holds.

## Trying it

`cargo test -p rwsm-gpu` runs the stored shaders on this PC, without macOS. `RWSM_GPU_DUMP=1` (below) also writes each shader that arrives into the folder `shaders` of the trial folder, and `macbench shaders [language version]` sends all test shaders. `cargo run -p rwsm-gpu --example translate -- <folder> <files>` writes the SPIR-V of such files for `spirv-val` and `spirv-dis`.

A trial is a VM folder whose `vm.toml` has a table `[trial]`. The engine then only reads the Mac's disk: what macOS writes goes into `changes.qcow2` in the trial's folder, and the run ends at the first restart or panic, with macOS's panic text in the log. `gpu = "<part of a GPU's name>"` in that table chooses the GPU. The table is for development; RWSM never writes it. `cache/gpu-setup.ps1` (not in Git) makes such a folder, with copies of the small files, so nothing in the Mac's own folder is written. `RWSM_GPU_DUMP=1` also logs each command of the work with its name and words, and every object that is new or changed, with the first words and the sum of a buffer's memory. That is what is on the Mac's screen, so it is only for development.

`RWSM_TIMES=1` writes a line every 2 s with how long each stage of drawing took, on this PC and on its GPU (`rwsm-gpu/src/times.rs`), and why the Mac's processors stopped. `gate rate moving`, `scroll` and `mission` count the pictures that Mac mode shows. Tests that count pictures need their window in front: Windows takes only about two a second from a window that is covered.

In macOS, `macbench` (built on Windows with `sh tests/bench/guest/build.sh`) has `device` (the GPU's variables), `classes` (the Metal driver's classes and methods), `buffer` (the pattern test), `triangle` (drawing and textures, compared pixel by pixel) `moving [seconds]` (a window that changes with every picture) and `commands [first case]`. Some cases of `commands` are stopped by Metal's own checks; it goes on with the next one.

A line `gpu: unknown command <number> in drawing work: <words>`, or `on channel <n>`, means that macOS sent something this document doesn't name. It comes once for each number.
