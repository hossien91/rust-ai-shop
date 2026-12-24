# دستور کار فاز ۴ (runtime sidecar) — انجام شد ✅

> **هدف:** پایان دادن به فاز ۴ نقشه راه: مدیریت sidecarها (فرآیند جدا مثل Node
> برای zenproxy یا aether) با **manifest امضاشده** — نصب، اجرا، بررسی سلامت،
> توقف و لاگ — به‌عنوان پیاده‌سازی دیگری از همان قرارداد `PluginRuntime`.
>
> **وضعیت نهایی:** انجام شد. پیاده‌سازی در `main` با کامیت‌های `32839be`
> (کد) و `beb6146` (مستندات) است.

## چه چیزی ساخته شد

- **`kernel`:** فیلد جدید `Manifest.sidecar` با ساختار `Sidecar`
  (`command`، `args`، `timeout_secs`) که به‌صورت جدول `[sidecar]` در
  `plugin.toml` نوشته می‌شود و **جزئی از بایت‌های امضاشده**
  (`canonical_bytes`) است: دستکاری دستور یا آرگومان‌ها بعد از امضا، امضا را
  می‌شکند (تست `the_sidecar_command_is_covered_by_the_signature`).
- **`plugin-sdk`:** واریانت جدید `Module::Sidecar(Box<SidecarModule>)` با
  payload باکس‌شده (پرهیز از lint `large_enum_variant`).
- **`host/src/sidecar.rs`:** `SidecarRuntime` که `PluginRuntime` را پیاده
  می‌کند:
  - پروتکل **JSON line روی stdin/stdout**: handshake اولیه
    `{"event":"ready","version":1}`، سپس `load` / `start` / `call` / `ping`
    (health) / `stop` با `id` درخواست؛ خطاها با کدهای `Status` همان ABI واسم
    (`2` = PermissionDenied و ...).
  - نگاشت `Sandbox`: `capabilities` → متغیر محیطی
    `RUST_AI_SHOP_CAPABILITIES` هنگام spawn، `project_root` →
    `RUST_AI_SHOP_PROJECT_ROOT`، `timeout` → ددلاین handshake و هر پاسخ؛ در
    صورت تایم‌اوت فرآیند **kill** می‌شود؛ `fuel` به فرآیند قابل تعمیم نیست و
    مستند شده.
  - لاگ `stderr` فرآند در `<data>/sidecar/<id>.log`؛ رویدادهای `log` پروتکل
    با گرنت `log` به `RuntimeServices::log` فوروارد می‌شوند.
  - `Drop` instance فرآیند را kill و reap می‌کند تا sidecar از host جا نماند.
- **`host/src/bin/sidecar-echo.rs`:** پلاگین نمونه — باینری مرجع که پروتکل
  را پیاده می‌کند (echo، kv.set/kv.get با بررسی گرنت، log، hang برای تست
  تایم‌اوت).
- **CLI:** دستور جدید
  `sidecar run ID [--tool NAME] [--input JSON] [--grant CAP]... [--timeout SECONDS]`
  که مانیفست را (مثل `verify` و fail-closed با `--trusted-keys`) راستی
  آزمایی می‌کند، گرنت‌ها را فقط از بین capabilityهای اعلام‌شده در مانیفست و
  فقط آنچه کاربر داده می‌پذیرد، سپس spawn → health → call اختیاری → stop →
  چاپ لاگ stderr.

## معیار پذیرش فاز ۴

- [x] `SidecarRuntime` پیاده‌سازی `PluginRuntime` است و `sidecar-echo`
      (فرآیند واقعی) داخل آن اجرا می‌شود.
- [x] **نصب:** `installer::install_from_dir` + `discover` در تست اول؛
      خودِ CLI از پوشهٔ نصب‌شده اجرا می‌شود.
- [x] **اجرا + بررسی سلامت:** `load`/`start`/`health` (ping) در تست‌ها و CLI.
- [x] **توقف:** `stop` تمیز، اطمینان از مردن فرآیند، و kill در `Drop`.
- [x] **لاگ:** stderr در `<data>/sidecar/<id>.log` و رویدادهای `log` پروتکل.
- [x] **manifest امضاشده:** `[sidecar]` در canonical_bytes؛ دستکاری →
      `BadSignature`؛ گرنت‌های CLI fail-closed.
- [x] تایم‌اوت سندباکس فرآیند hung را kill می‌کند (تست
      `sidecar_call_timeout_kills_a_hung_process`).
- [x] `cargo fmt --check`، `clippy --workspace --all-targets -D warnings` و
      `cargo test` (kernel + plugin-sdk + host، شامل ۷ تست sidecar) سبز.
- [x] روی `main` push شده و CI سبز: اجرا
      [51525858352](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51525858352).

## نکات برای فاز ۵

- sidecarهای واقعی (zenproxy به‌صورت بازنویسی WASM در فاز ۱۰ — nodejs-mobile
  حذف شد؛ aether در فاز ۱۱) همین پروتکل را پیاده می‌کنند؛ `sidecar-echo` الگو است.
- گرانت‌های sidecar فقط از طریق متغیر محیطی به فرآیند می‌رسد؛ فرآیند نمی‌تواند
  بیشتر از آنچه داده شده مصرف کند (در فرآیندهای واقعی HTTP باید خودش هم
  رعایت کند — لایهٔ دوم).
- اگر runtime خواست به‌صورت پلاگین جدا شود (نقشه راه: `plugins/runtime-*`)،
  مرز `PluginRuntime` همین است و فقط جابه‌جایی ماژول لازم است.
