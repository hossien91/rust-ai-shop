# Core ABI v1 — `core.wasm` ↔ native engine

This document freezes the interface between the updatable brain (`crates/core`,
package `raishop-core`, shipped as `core.wasm`) and the native wasmtime engine
(`crates/host` / `crates/host-android`). It is the Phase 16 contract; changing it
requires bumping `CORE_ABI_VERSION` and `abi` in `core.toml`.

## Why this split

A `wasm32-wasip1` module cannot instantiate other WASM modules without embedding
a second interpreter, so plugins never run *inside* `core.wasm`. The split is:

- **core** owns policy: HTTP routing, bearer auth, CSP/static UI routes, the
  approval/access gate, plugin-manager decisions and the plugin-admin HTTP
  routes. It never touches sockets, the filesystem, the network or the clock
  directly.
- **native** owns execution and I/O: the TCP listener and HTTP parsing, the
  wasmtime engine, real plugin instances, the `ui_store`/`core_store`/`bootstrap`
  files, Keystore secrets, HTTP egress, KV storage, logging and JNI.

`kernel` stays a registry-only library crate (the CI guard keeps it free of
runtime dependencies); core may depend on it as a library.

## Truth and trust

`core.toml` is part of `core.zip` and is the authority for the installed core:

```toml
id = "core"            # must be exactly "core"
name = "AI Shop Core"
version = "0.1.0"      # independent semver of the brain package
abi = 1                # must equal the native CORE_ABI_VERSION
host_min = "0.1.0"     # minimum native host version (semver)
```

The catalog entry carries the same `version`/`abi` for early rejection, but the
native engine re-validates the extracted manifest. Core packages are unsigned
transport packages pinned by SHA-256, with the same trust level as the existing
UI/plugin catalog. Precompiled native code (AOT `c.wasm`) is **not** part of ABI
v1: deserializing machine code from an unsigned catalog would be a sandbox
escape. Phase 16 uses Cranelift JIT; AOT is a later, signed/pinned optimisation.

## Memory model

All pointers are byte offsets into the core module's linear memory (WASI
preview1 memory). Core owns its allocator:

- `core_alloc(size: i32) -> i32` — allocate `size` zeroed bytes from a per-request
  request arena and return the offset (`0` on failure).
- `core_free(ptr: i32, len: i32)` — optional no-op; the arena is reset by the
  next call to `core_reset`.
- `core_reset()` — free every allocation made through `core_alloc` so far. The
  native engine calls it once before writing a new request. The response buffer
  is not part of the arena and stays valid until the next `handle_http`.

The native engine validates every `(ptr, len)` against the current memory size
before reading or writing.

## Exports (core → native)

| export | signature | meaning |
|---|---|---|
| `core_abi_version` | `() -> i32` | returns `1` |
| `core_alloc` | `(i32) -> i32` | request-arena allocation |
| `core_free` | `(i32, i32)` | no-op |
| `core_reset` | `()` | clear the request arena |
| `core_init` | `(ptr: i32, len: i32) -> i32` | one-time config; `0` ok, non-zero error |
| `handle_http` | `(method_ptr, method_len, path_ptr, path_len, headers_ptr, headers_len, body_ptr, body_len: i32) -> i64` | route one request |

`handle_http` returns a packed value: `((ptr as u32 as u64) << 32) | (len as u32 as u64)`,
where `ptr`/`len` describe the UTF-8 JSON response in core memory. `0` means the
core could not produce a response (native answers `503`). The core must not trap
for ordinary bad input; it returns a `4xx`/`5xx` response instead.

Request fields:

- `method` — UTF-8 uppercase HTTP method (`GET`, `POST`, ...).
- `path` — raw request target including the query string (`/catalog?url=...`).
- `headers` — UTF-8 JSON array of `[name, value]` pairs (order preserved, names
  as received; core compares them case-insensitively).
- `body` — raw request body bytes.

Response JSON:

```json
{
  "status": 200,
  "headers": [["content-type", "application/json"], ["cache-control", "no-store"]],
  "body_b64": "<base64 of the exact body bytes>"
}
```

`headers` only carries route-specific headers; native always adds
`Content-Length`, `Connection: close` and (when absent) `Content-Type:
application/json`. Native rejects malformed response JSON or an invalid status
with `503`. `body_b64` may be empty. For future streaming, a response may carry
`"stream_b64": ["<chunk>", ...]` instead of `body_b64`; native writes those
chunks with chunked transfer encoding and flushes each one. ABI v1 cores only
need to emit `body_b64`.

`core_init` config JSON:

```json
{
  "token": "<loopback bearer token, empty disables auth>",
  "platform": "android" | "desktop" | "server",
  "host_version": "0.1.0",
  "catalog_url": "https://…/catalog-v2.json"
}
```

Paths are deliberately not passed: core reaches storage only through scoped host
functions with opaque root names.

## Imports (native → core), module `raishop`

Buffer convention for every `host_*` function taking a JSON/input buffer and an
output buffer, `(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64`:

- On success write the result into guest memory at `out` (at most `out_cap`
  bytes) and return the number of bytes written (`>= 0`).
- If the result does not fit, write nothing (or a truncated prefix) and return
  `-needed` where `needed > 5` is the required capacity. The caller grows its
  buffer and retries.
- On failure return `-status` (`1` Error, `2` PermissionDenied, `3`
  UnsupportedTool, `4` InvalidInput, `5` ApprovalDenied) and, when it fits, write
  a **NUL-terminated** human-readable error message into `out` (so the caller
  reads until the first NUL or `out_cap`). A `needed > 5` return is a capacity
  request, never an error message.
- `host_log` returns `0` or a positive status code.

| import | input | output |
|---|---|---|
| `host_log(level: i32, ptr: i32, len: i32) -> i32` | UTF-8 log line | — |
| `host_http(ptr,len,out,out_cap) -> i64` | `{"url","method","headers":[[k,v]],"body_b64"?}` | `{"status":u16,"headers":[[k,v]],"body_b64":"…"}` |
| `host_kv_get(ptr,len,out,out_cap) -> i64` | key (UTF-8) | raw value bytes |
| `host_kv_set(ptr,len,out,out_cap) -> i64` | `{"key":"…","value_b64":"…"}` | empty |
| `host_fs(ptr,len,out,out_cap) -> i64` | `{"root":"ui"|"data"|"plugins"|"core"|"logs","op":"read"|"write"|"list"|"stat"|"mkdir"|"remove","path":"…","content_b64"?}` | `read`: raw bytes; others: JSON |
| `host_secret(ptr,len,out,out_cap) -> i64` | secret name (UTF-8) | raw secret bytes |
| `host_clock(ptr,len,out,out_cap) -> i64` | empty or `{}` | `{"now_ms":u64,"monotonic_ms":u64}` |
| `host_ui(ptr,len,out,out_cap) -> i64` | `{"op":"status"}` or `{"op":"reload"}` or `{"op":"read","path":"app.js"}` | `status`/`reload`: JSON; `read`: raw bytes |
| `host_plugin(ptr,len,out,out_cap) -> i64` | JSON op (below) | JSON op result |
| `host_info(ptr,len,out,out_cap) -> i64` | empty | `{"platform","host_version","abi","catalog_url"}` |
| `host_core(ptr,len,out,out_cap) -> i64` | `{"op":"set_catalog_url","url"}`, `{"op":"install","url"?,"force"?}`, `{"op":"rollback"}`, `{"op":"status"}`, `{"op":"install_ui","url"?}`, `{"op":"rollback_ui"}`, or `{"op":"restart"}` | JSON |

`set_catalog_url` persists the catalog origin the core is allowed to fetch for
package operations (the `https://` scheme is required); the host adds that
origin to its catalog allowlist. `install` with `force:true` replaces the live
core through `candidate/` and keeps the replaced slot as `previous/`; without
`force` an already valid core is left alone. `restart` is reserved and returns
an error because the core cannot replace itself in-process; a newly installed
core becomes active on the next boot.

`host_http` uses the same request/response contract as the plugin `host_http`
(allowlist enforced natively: exact host or `*`; `https://` only; timeouts and a
response size cap; `body_b64` for arbitrary bytes). Core's own allowlist is a
fixed native policy for catalog/release hosts. The native engine also enforces
a hard per-request timeout and a fuel/epoch budget for `handle_http`.

### `host_plugin` operations

Every op is a JSON object with `"op"`. Results are JSON objects. Errors are
returned as a negative status with a message (e.g. plugin call failures → `-1`).

| op | request | result |
|---|---|---|
| `tools` | `{}` | `{"tools":[{…}]}` (tool descriptors as `GET /tools` expects) |
| `is_write` | `{"tool":"…"}` | `{"write":bool}` |
| `routes` | `{}` | `{"routes":[{"method","path","tool"},…]}` |
| `call` | `{"tool":"…","input_b64":"…"}` | `{"output_b64":"…"}` |
| `call_from` | `{"plugin":"…","tool":"…","input_b64":"…"}` | `{"output_b64":"…"}` |
| `providers` | `{}` | providers JSON (`{"selection":{…},"roles":{…}}`) |
| `select_provider` | `{"role":"…","plugin":"…"}` | providers JSON |
| `plugins` | `{}` | `{"plugins":[…]}` |
| `install` | `{"request":{…}}` | install result JSON |
| `uninstall` | `{"id":"…"}` | result JSON |
| `enable` / `disable` | `{"id":"…"}` | result JSON |
| `reload` | `{}` | result JSON |
| `rollback` | `{"plugin"?:"…","steps"?:n}` | `{"rolled_back":[…],"plugins":[…]}` |

`install` accepts one of `archive_base64`, `url` or `dir`, plus optional
`overwrite` and `sha256`. An overwrite keeps the replaced plugin directory as a
history backup and records an `update` entry so `rollback` restores the
previous version. A history write failure is ignored (the new plugin stays in
place), while a reload failure is returned as an error after the new directory
has already replaced the old one.

Native keeps the loaded plugin instances, the service bridge and
`providers.json`/`plugins.lock` persistence; core decides *what* to ask for.
Plugin-to-plugin `call_service` is resolved natively against the bridge table
native already owns, so a plugin call never re-enters core.

### `host_ui`

`read` resolves `path` under the live UI `current/` slot (flat layout accepted
for old fixtures) with the same traversal/symlink guards the native server used;
path errors are `InvalidInput`/`Error` with a message. `status` and `reload`
mirror `ui_store::status` / `ui_store::bump_reload`.

### Core-owned routes

All routes currently in `crates/host/src/serve.rs::route` move to core with the
same status codes and JSON shapes, including `/live`, `/health`, `/tools`,
`/usage`, `/providers`, `/access`, `/plugins`, `/plugins/*`, `/call`,
`/catalog`, `/v1/models`, `/v1/chat/completions`, `/ui/status`, `/ui/reload`,
`/packages`, `/packages/*`, plugin-registered routes and static `GET /` +
`GET /ui/*` (CSP as today).

Package routes:

| route | body | purpose |
|---|---|---|
| `GET /packages` | — | channel, catalog URL, core slots (including failed ones), UI and plugin state |
| `POST /packages` | `{"id":"core"\|"ui"\|"<plugin>","channel"?:"stable"\|"dev"}` | install/update a package from the resolved catalog |
| `POST /packages/{id}/install` | optional `{"channel"?:…}` | install/update one package; `core`/`ui` are approval-gated, plugin installs use the normal plugin policy |
| `POST /packages/{id}/rollback` | optional `{"approval":"…"}` | roll back core via A/B slots, UI via `previous/`, plugins via history |
| `POST /packages/{id}/channel` or `POST /packages/channel` | `{"channel":"stable"\|"dev"}`; the direct `/packages/channel` form also requires `"id"` | persist the selected channel (`data/channel.json`) |
| `POST /packages/catalog` | `{"url":"https://…"}` | persist the catalog URL (`data/catalog.json`) and update the host allowlist |
| `POST /packages/rollback` | legacy `{"id":"core","approval"?:"…"}` | compatibility alias for `/packages/{id}/rollback` |

Core/UI installs, package rollbacks, channel and catalog changes, and
`DELETE /plugins/{id}` are approval-gated with `requires_approval`/`approval`
in `ask` mode; `DELETE /plugins/{id}` retries with the approval token in the
JSON body. Plugin installs through `/packages` keep the ordinary plugin-admin
policy and are not wrapped in a package approval prompt.
Bearer auth and the `readonly`/`full`/`ask` approval gate are owned by core, with
the same exceptions (`GET /ui/*`, `/`, `/health`, `/live` need no bearer).

## Native core store (A/B)

```
<filesDir>/core/
  current/    core.toml + core.wasm   # active, last known-good
  previous/   core.toml + core.wasm   # rollback target
  candidate/  core.toml + core.wasm   # verified, staged, not yet booted
  failed/     <version>-<sha>/…       # quarantined broken slots, never booted
  version     # monotonic activation counter
  prev_ver    # counter of previous/
  state.json  # optional diagnostics
```

Boot: if a verified `candidate` exists, activate it (`current → previous`,
`candidate → current`); instantiate `current`, call `handle_http` with
`GET /live` under a hard 5 s budget (epoch interruption/fuel). Success requires
status 200 and body `{"status":"ok"}` without touching plugins/network/fs. On
failure: log to `host.log.jsonl` (+ stderr), move broken `current` to `failed/`,
move `previous → current`, bump `version`, and probe the previous core with its
own 5 s budget. If neither is healthy, do not bind the listener; return a clear
diagnostic so `boot.html` can offer «تعمیر/دانلود core». Failed slots are never
auto-booted, so a broken core cannot cause a boot loop.

The UI watchdog (`uiReady`, 5 s, `AndroidBridge`) stays UI-only and never
triggers core rollback; core boot failure never arms it.

## Packaging and catalog v2

`crates/core/core.toml` is the manifest; CI copies it and the built
`raishop_core.wasm` (renamed `core.wasm`) into a staged `core-pack/` directory.
`scripts/plugin-catalog.py --core-pack core-pack --ui-dir ui [--channel stable]`
builds `core.zip` (exactly `core.toml` + `core.wasm` at the root, deterministic
zip) and writes `catalog-v2.json` with the core entry first:

```json
{"kind":"core","id":"core","name":"AI Shop Core","version":"0.1.0",
 "roles":[],"requires":[],"runtime":"wasm","abi":1,
 "size":123,"sha256":"<64 hex over core.zip>",
 "url":"https://github.com/…/releases/download/plugins/core.zip"}
```

Every v2 entry carries `runtime`: `"wasm"` for core/ui/wasm plugins. Since
Phase 18 the catalog script skips `[sidecar]` plugins entirely, so packaged
entries are always `"wasm"`; missing `runtime` is still read as `"wasm"` for
backward compatibility. Android and the server/router reject any non-`wasm`
runtime; desktop hosts can still run an explicitly installed sidecar via the
CLI. `catalog.json` v1 stays byte-shape unchanged. Top-level
`"channel"` (default `stable`) is recorded by the catalog script and shown by
`GET /packages`; the core persists the operator's choice and resolves the dev
catalog from the stable release URL by mapping `.../plugins/catalog-v2.json`
to `.../plugins-dev/catalog-v2.json` (or `catalog-v2.json` to
`catalog-v2-dev.json` for other layouts). A request-level `url`/`catalog_url`
override wins over channel resolution. CI publishes both the stable `plugins`
release and the rolling `plugins-dev` release from the same commit.
