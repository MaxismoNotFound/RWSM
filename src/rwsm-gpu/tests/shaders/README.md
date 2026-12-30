# Compiled shaders for the tests

Each file is one function as macOS 26.7.5 handed it to the engine: our own source, [`../shaders.metal`](../shaders.metal), compiled by macOS's Metal. `vs`, `fs` and `work` are those of `macbench gpu`; the ones that start with `old_` are the same three, asked for by a program that is marked as built without a known SDK, so that Metal took language version 1.1.

To make them again: `macbench shaders` in macOS while the engine runs with `RWSM_GPU_DUMP=1`. It writes every shader that arrives into `shaders` in the VM's folder, named task, object and hash. The function's name stands in the file after `NAME`.

`../run.rs` runs them on every GPU of the PC and compares with results worked out on the processor. It only passes as "nothing was run" when there is no GPU with Vulkan 1.3. With `VK_LAYER_PATH` set to the `Bin` folder of a Vulkan SDK, the validation layer checks along. `samplers`, `more_samplers`, `more_textures` and `samples`/`dots` are only translated, and the kernels among them also accepted by the driver; their results aren't compared.
