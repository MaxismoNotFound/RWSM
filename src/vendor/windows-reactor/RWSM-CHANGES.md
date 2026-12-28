# Changes by RWSM

Copy of the `windows-reactor` 0.101.0 crate ([microsoft/windows-rs](https://github.com/microsoft/windows-rs), `crates/libs/reactor`, commit `ac9f713f12ba61f08ad93636c7b5d602988b8320`), `MIT OR Apache-2.0`.

Changed:

- `Border::wiggle` and `Border::hop`, looping animations for the library's edit mode and opening apps (`native/winui/loops.rs` is new; `generated.rs`, `generated_declarations.rs`, `native/generated.rs` and `native/winui/mod.rs` call it).
- `generated.rs`: a Border's `TranslationTransition` is applied before its `Translation`, so both can change at once.
- `Cargo.toml`: the lint settings are removed, but for the one that names the crate's own `cfg`.
