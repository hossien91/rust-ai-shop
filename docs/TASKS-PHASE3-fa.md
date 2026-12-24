# دستور کار فاز ۳ (WASM runtime) — انجام شد ✅

> **هدف:** پایان دادن به فاز ۳ نقشه راه: اجرای واقعی پلاگین WASM روی extism/wasmtime با
> پیاده‌سازی قرارداد `PluginRuntime`، host functionهای capability-based و تست‌های واقعی.
>
> **وضعیت نهایی:** انجام شد. پیاده‌سازی در `main` کامیت `2ab3ef4` است
> (`crates/host/src/runtime.rs`، حدود ۱۳۱۰ خط)؛ هر ۷ host function پیاده‌اند،
> نگاشت fuel/timeout/project_root/http انجام شده، و `hello-tool` واقعی
> end-to-end تست می‌شود. `cargo test --workspace`، `clippy -D warnings` و
> `fmt --check` هر سه سبزند. شاخهٔ قدیمی `phase3/runtime-wasm` در worktree زیر
> `/tmp/opencode/phase3/runtime-wasm` دیگر لازم نیست (حذفش در صورت تمایل امن است).

## وضعیت فعلی (قبل از شروع سشن جدید بررسی شود)

- ریپو: `leverpol9797/rust-ai-shop` (محلی: `/root/projects/rust-ai-shop`).
- `main` شامل:
  - `kernel` فقط رجیستری (سرویس/پلاگین/capability/چرخهٔ عمر/ترتیب راه‌اندازی/رویدادها).
  - `host` با installer، manifest امضاشده، enable/disable/update، history/rollback/doctor،
    `tool-fs` (خواندن آزاد داخل ریشهٔ پروژه، نوشتن با `fs` + تأیید متصل به hash).
  - `plugin-sdk` با Interface موتور-مستقل: `Module`, `Sandbox`, `RuntimeServices`,
    `PluginRuntime`, `PluginInstance` در `crates/plugin-sdk/src/runtime.rs`.
  - `plugins/hello-tool`: پلاگین نمونهٔ WASM (extism-pdk) که ABI را export می‌کند.
- **کار ناتمام:** worktree `/tmp/opencode/phase3/runtime-wasm` روی شاخهٔ `phase3/runtime-wasm`.
  `crates/host/src/runtime.rs` نوشته شده ولی commit نشده؛ `crates/host/src/lib.rs` تغییر محلی دارد.
  آخرین commitهای آن: `2cd3f35` (merge main)، `46e8fab` (wat برای تست‌ها).
- `extism 1.42` وابستگی `host` است؛ `wasm32-wasip1` نصب است؛ `wat` dev-dependency تست‌هاست.

## دستورات (به ترتیب)

1. **بررسی وضعیت**
   ```bash
   cd /root/projects/rust-ai-shop
   git log --oneline -5
   git -C /tmp/opencode/phase3/runtime-wasm status
   git -C /tmp/opencode/phase3/runtime-wasm log --oneline -5
   ```
2. **ادامهٔ کار در همان worktree** (`/tmp/opencode/phase3/runtime-wasm`)، نه در `main`:
   - `crates/host/src/runtime.rs` را کامل کن:
     - `WasmRuntime` باید `PluginRuntime` را پیاده کند: `name() = "wasm"`،
       `supports() = matches!(module, Module::Wasm(_))`،
       `instantiate(module, sandbox, services) -> Box<dyn PluginInstance>`.
     - `WasmInstance` باید `PluginInstance` را پیاده کند: `manifest/load/start/stop/call`.
     - ABI (از `plugin-sdk/src/wasm.rs`): exportهای `plugin_manifest`, `plugin_load`,
       `plugin_start`, `plugin_stop`, `plugin_call`؛ ورودی از طریق extism memory؛
       پاکت فراخوانی: `{"tool":"...","input":<JSON>}`.
     - نگاشت `Sandbox`: `fuel` → `with_fuel_limit`، `timeout` → `with_timeout`،
       `Capability::Http(hosts)` → `with_allowed_host`، `project_root` → ریشهٔ خواندن.
     - نگاشت `RuntimeServices` به host functionها: `host_log(level, ptr, len) -> i32`،
       `host_kv_get`، `host_kv_set`، `host_require(cap_ptr, cap_len) -> i32` (بدون گرنت = 2).
       هر host function با اشاره‌گر بد باید کد خطا برگرداند، نه panic.
   - تست‌ها در `crates/host/src/runtime.rs` (inline، `mod tests`):
     - یک ماژول WASM کوچک با WAT (`wat` crate) که `plugin_manifest` و `plugin_call` را export کند.
     - تست: manifest درست پارس شود؛ call موفق؛ capability رد شود؛ حلقهٔ بی‌نهایت با fuel trap شود.
     - اگر WAT پیچیده شد، می‌توانی از artifact ساخته‌شدهٔ `plugins/hello-tool`
       (`target/wasm32-wasip1/release/hello_tool.wasm`) در تست استفاده کنی.
3. **سبز کردن همه‌چیز**
   ```bash
   source ~/.cargo/env
   cargo test -p host
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   cargo fmt --check
   ```
4. **کامیت در همان شاخه**
   ```bash
   cd /tmp/opencode/phase3/runtime-wasm
   git add -A
   git -c user.name="leverpol9797" \
       -c user.email="leverpol9797@users.noreply.github.com" \
       commit -m "feat(host): WASM runtime implements PluginRuntime"
   ```
5. **ادغام در main** (در `/root/projects/rust-ai-shop`)
   ```bash
   git merge --no-ff -m "merge: phase 3 WASM runtime" phase3/runtime-wasm
   cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
   git push origin main
   git worktree remove --force /tmp/opencode/phase3/runtime-wasm && git branch -d phase3/runtime-wasm
   ```

## قواعد ثابت پروژه

- **هسته فقط رجیستری** است؛ هیچ منطق دامنه‌ای، I/O یا runtime در `crates/kernel` نرود
  (CI با گارد بررسی می‌کند).
- **خواندن آزاد، نوشتن با `fs`:** ابزار فایل داخل ریشهٔ پروژه آزاد می‌خواند؛ هر تغییر
  نیاز به capability `fs` و تأیید متصل به hash آرگومان‌ها دارد.
- پلاگین‌ها فقط به `kernel`/`plugin-sdk` وابسته‌اند؛ هرگز به `host`.
- کلیدها و secrets فقط در Keystore اندروید (لایهٔ Kotlin)؛ هیچ کلیدی در Rust یا فایل‌های dep.
- tmpfile/dataset تست فقط با `tempfile`؛ بدون شبکهٔ خارجی در تست‌ها.
- هر کار روی شاخهٔ خودش در worktree جدا تا تداخل نباشد.

## معیار پذیرش فاز ۳

- [x] `WasmRuntime` پیاده‌سازی `PluginRuntime` است و `plugins/hello-tool` (یا WAT) داخل آن اجرا می‌شود.
- [x] `host_log`، `host_kv_get/set` و `host_require` در سندباکس کار می‌کنند؛ بدون گرنت خطای ۲.
- [x] fuel limit حلقهٔ بی‌نهایت را متوقف می‌کند.
- [x] `cargo test --workspace`، clippy `-D warnings` و fmt سبز.
- [x] روی `main` ادغام و push شده.

## فاز بعدی (۴): runtime-native

مدیریت sidecarها (فرآیند جدا مثل Node برای zenproxy یا aether) با manifest امضاشده:
نصب، اجرا، بررسی سلامت، توقف و لاگ؛ پیاده‌سازی دیگری از همان `PluginRuntime`.
معیار: یک sidecar آزمایشی نصب، اجرا و متوقف شود.
