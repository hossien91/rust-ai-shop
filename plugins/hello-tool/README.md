# hello-tool

A sample Extism plugin. It is a *tool-only* plugin: it provides no service,
asks only for the `log` capability and exposes one tool:

| Tool          | Input               | Output                  |
| ------------- | ------------------- | ----------------------- |
| `hello.greet` | `{"name":"Ada"}`    | `{"message":"hello, Ada"}` |

`plugin.toml` is what the host registers; the module reports the same manifest
through its `plugin_manifest` export, and a test keeps the two in sync.

## Build

```bash
cd plugins/hello-tool
cargo build --target wasm32-wasip1 --release
```

The artifact lands at:

```text
plugins/hello-tool/target/wasm32-wasip1/release/hello_tool.wasm
```

`plugins/hello-tool/.cargo/config.toml` sets the target directory locally, so
the artifact stays next to the plugin instead of in the workspace `target/`.
Run from the workspace root (`cargo build -p hello-tool --target wasm32-wasip1
--release`) and Cargo uses the workspace target directory instead:
`target/wasm32-wasip1/release/hello_tool.wasm`.

The artifact is not copied into the repository; the runtime loads the file
from `target/` (or from wherever a host installs it).

## Exports

The exported entry points implement the ABI documented in
`crates/plugin-sdk/src/wasm.rs`:

| Export            | Purpose                                              |
| ----------------- | ---------------------------------------------------- |
| `plugin_manifest` | Writes the manifest as UTF-8 JSON to the output.    |
| `plugin_load`     | Creates the instance and runs `on_load`.            |
| `plugin_start`    | Runs `on_start`.                                    |
| `plugin_stop`     | Runs `on_stop`; the instance can be started again.  |
| `plugin_call`     | Dispatches one tool call and writes its output.     |

`plugin_call` reads one JSON envelope as the Extism input:

```json
{"tool":"hello.greet","input":{"name":"Ada"}}
```

`input` may be omitted or `null`. The tool's raw output bytes become the
Extism output. A failure sets the Extism error and returns the
`plugin_sdk::wasm::Status` code (`4` for invalid input, `3` for an unknown
tool, `2` for a missing capability, `1` otherwise).

The plugin imports one host function, `host_log(level, ptr, len)` in the
`extism:host/user` namespace, because `log` is the only capability it asks
for. The log level is Extism's: trace 0, debug 1, info 2, warn 3, error 4.

## Tests

```bash
cargo test -p hello-tool
```

The native tests cover the pure logic (input parsing and the greeting), the
manifest values, the `plugin.toml`/manifest sync and the tool dispatch with a
recording context. The ABI entry points are gated behind
`#[cfg(target_family = "wasm")]`, because the `extism_pdk` macros only build for
the wasm target; the wasm build above compiles them.
