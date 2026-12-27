# jniLibs (prebuilt native host)

Place the cargo-built library here before `assembleDebug`:

```
jniLibs/arm64-v8a/libhost_android.so
jniLibs/x86_64/libhost_android.so
```

Build on the host (with the Rust Android targets installed):

```bash
cargo build -p host-android --target aarch64-linux-android --release
cargo build -p host-android --target x86_64-linux-android --release
# then copy target/<triple>/release/libhost_android.so into the dirs above
```

No Gradle/Native build is wired in this module: the `.so` files are
inputs here, not build outputs. `abiFilters = arm64-v8a, x86_64` in
`app/build.gradle.kts` keeps the APK to these two ABIs.
