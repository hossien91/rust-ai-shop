# دستور کار فاز ۳ (WASM runtime) — انجام شد ✅

> **هدف:** پایان دادن به فاز ۳ نقشه راه: اجرای واقعی پلاگین WASM روی
> extism/wasmtime با پیاده‌سازی قرارداد `PluginRuntime`، host functionهای
> capability-based و تست‌های واقعی.
>
> **وضعیت نهایی:** انجام شد. پیاده‌سازی در `main`: قرارداد موتور-مستقل
> `PluginRuntime` در کامیت `2e005d5`، ماژول اجرا در `2ab3ef4`
> (`crates/host/src/runtime.rs`، ۱۳۱۱ خط)، پلاگین نمونهٔ `hello-tool` در
> `d7fff24` (ادغام `ff25a4f`) و ابزار `tool-fs` در `1a4b24d` (ادغام
> `00be809`). هر ۷ host function پیاده‌اند، نگاشت fuel/timeout/project_root/
> http انجام شده، و `hello-tool` واقعی end-to-end تست می‌شود.
> `cargo test --workspace`، `clippy -D warnings` و `fmt --check` هم محلی و هم
> در CI سبزند.

## چه چیزی ساخته شد

**۱. قرارداد موتور (`crates/plugin-sdk/src/runtime.rs`)**
- `Module` / `Sandbox` / `RuntimeServices` / `PluginRuntime` /
  `PluginInstance`: موتور جدید = پیاده‌سازی جدید، بدون تغییر kernel یا
  حلقهٔ ایجنت.

**۲. موتور WASM (`crates/host/src/runtime.rs`)**
- `WasmRuntime` پیاده‌سازی `PluginRuntime` (`name()=="wasm"`، فقط
  `Module::Wasm`) با extism 1.42 / wasmtime.
- exportهای `plugin_manifest`، `plugin_load`، `plugin_start`، `plugin_stop`،
  `plugin_call` با پاکت `{"tool":"...","input":<JSON>}`.
- ۷ host function: `host_log`، `host_kv_get`، `host_kv_set`، `host_http`،
  `host_secret`، `host_spawn`، `host_require` — ثبت آن‌ها عمداً بدون قید است
  تا خطای نبودِ گرنت `PermissionDenied` تایپ‌شده (کد ۲) باشد، نه trapِ
  linker.
- نگاشت `Sandbox`: `fuel` → `with_fuel_limit`، `timeout` → timeout extism،
  `Capability::Http(hosts)` → `allowed_hosts`، `project_root` → mount
  فقط‌خواندنی.

**۳. پلاگین نمونه و CI**
- `plugins/hello-tool`: پلاگین WASM با extism-pdk که ABI را export می‌کند؛
  باینری `hello_tool.wasm` build می‌شود و تست `hello_tool_end_to_end` آن را
  واقعاً اجرا می‌کند.
- **باگ CI کشف و رفع شد (`7190241`، ادغام `d369e8e`):** چون
  `hello_tool.wasm` در مخزن نیست، تست در CI قبلاً **رد (skip) می‌شد** بی‌آنکه
  اجرا شود؛ حالا workflow قبل از تست‌ها مرحلهٔ «Build hello-tool WASM plugin»
  را دارد و در خودِ تست، نبود artifact در CI با panic شکست می‌خورد.
- `tool-fs` (`crates/host/src/tool_fs.rs`): خواندن آزاد داخل ریشهٔ پروژه،
  نوشتن فقط با capability `fs` و تأیید متصل به hash آرگومان‌ها.

## معیار پذیرش فاز ۳

- [x] `WasmRuntime` پیاده‌سازی `PluginRuntime` است و `plugins/hello-tool`
      (یا WAT) داخل آن اجرا می‌شود.
- [x] `host_log`، `host_kv_get/set` و `host_require` در سندباکس کار می‌کنند؛
      بدون گرنت خطای ۲ (`host_log_without_capability_is_denied`).
- [x] fuel limit حلقهٔ بی‌نهایت را متوقف می‌کند
      (`fuel_limit_traps_an_infinite_loop`).
- [x] `cargo test --workspace`، clippy `-D warnings` و fmt سبز.
- [x] روی `main` ادغام و push شده.

## شواهد تست و CI

تست‌های inline در `crates/host/src/runtime.rs` (محل درستِ تست‌ها همین است،
نه `tests/runtime.rs`): `runtime_name_is_wasm`،
`runtime_supports_only_wasm_modules`، `instantiate_rejects_script_modules`،
`minimal_wat_lifecycle`، `host_log_without_capability_is_denied`،
`fuel_limit_traps_an_infinite_loop`، `hello_tool_end_to_end`،
`builtins_services_serves_log_and_kv_and_denies_the_rest`.

- CI اجرای `edc92d9`: [51507301786](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51507301786)
  — `fmt, clippy, test` و `kernel stays registry-only` سبز.
- CI اجرای `d369e8e` (با build واقعی WASM): [51515308608](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51515308608)
  — `hello_tool_end_to_end ... ok` واقعاً اجرا شد (مرحلهٔ Build سبز، ۸ تست
  runtime پاس).

## قواعد ثابت پروژه

- **هسته فقط رجیستری** است؛ هیچ منطق دامنه‌ای، I/O یا runtime در
  `crates/kernel` نرود (CI با گارد بررسی می‌کند).
- **خواندن آزاد، نوشتن با `fs`:** ابزار فایل داخل ریشهٔ پروژه آزاد می‌خواند؛
  هر تغییر نیاز به capability `fs` و تأیید متصل به hash آرگومان‌ها دارد.
- پلاگین‌ها فقط به `kernel`/`plugin-sdk` وابسته‌اند؛ هرگز به `host`.
- کلیدها و secrets فقط در Keystore اندروید (لایهٔ Kotlin)؛ هیچ کلیدی در Rust
  یا فایل‌های dep.
- tmpfile/dataset تست فقط با `tempfile`؛ بدون شبکهٔ خارجی در تست‌ها.
- هر کار روی شاخهٔ خودش در worktree جدا تا تداخل نباشد.

## وضعیت شاخه‌ها

شاخهٔ `phase3/runtime-wasm` ادغام شده و دیگر لازم نیست (کار در `main`
ادامه یافت؛ worktree آن قبلاً حذف شده).
