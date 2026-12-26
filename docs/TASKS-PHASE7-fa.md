# فاز ۷ — چهار پلاگین ابزار WASM

این سند کار انجام‌شدهٔ فاز ۷ را ثبت می‌کند: چهار پلاگین ابزار مستقل
(`tool-fs`، `tool-shell`، `tool-logs`، `tool-system`) به‌عنوان پلاگین‌های
WASM که هرکدام نصب/حذف بدون بیلد هسته را اثبات می‌کنند، به‌علاوهٔ چهار
host function جدید که لایهٔ ABI برای آن‌ها ساخته شد.

## ۱. تصمیم‌ها

| تصمیم | انتخاب | چرا |
|---|---|---|
| مرز هر ابزار | **یک پلاگین مستقل با `provides` خودش** (`fs`، `shell`، `logs`، `system`) | معیار پذیرش فاز: «هر ابزار یک پلاگین مستقل؛ نصب/حذف بدون بیلد»؛ ایجنت بعداً از طریق پل سرویس به نقش (نه شناسهٔ پلاگین) وصل می‌شود |
| گسترش ABI | چهار host function جدید: `host_fs`، `host_exec`، `host_log_read`، `host_system` با همان قرارداد `(in, out, cap)` | یکنواختی با `host_kv_get`/`host_http`؛ مهمان فقط از طریق import به دنیای بیرون دسترسی دارد |
| مدل مجوز `fs` | خواندن **همیشه آزاد** در ریشهٔ پروژه؛ نوشتن فقط با grant صریح `fs:<root>` (اصل «ایجنت همهٔ کد را می‌بیند») | خواندن = دیدن هسته (مجاز)، نوشتن = تغییر (نیازمند grant و تأیید) |
| مدل مجوز `exec` | `process` + **تأیید کاربر** با hash آرگومان‌ها؛ ردِ تأیید = `ApprovalDenied` | مدل هرگز تأیید نمی‌دهد؛ تأیید به hash گره خورده (همان اصل اپ مرجع) |
| پیش‌فرض Context | متدهای جدید `fs`/`exec`/`log_read`/`system_info` در trait با **پیش‌فرض رد** (deny-by-default) | پلاگینی که capability ندارد خطای تایپ‌شده می‌گیرد، نه سکوت؛ پیاده‌سازی فقط جایی لازم است که واقعاً سیم‌کشی شده |
| ساختار هر پلاگین | منطق خالص در `lib.rs` (تست‌پذیر native با Context ضبط‌کننده) + `abi.rs` فقط با `#[cfg(target_family = "wasm")]` | همان الگوی `model-openai`/`agent`؛ `cargo check` معمولی هرگز `abi.rs` را نمی‌بیند (درس مهم فاز ۷ — پایین) |

## ۲. اجزای اجراشده

### چهار پلاگین (`plugins/tool-*`)

| پلاگین | ابزار | capabilityها | `provides` |
|---|---|---|---|
| `tool-fs` | `fs.read` (آزاد در ریشه)، `fs.write` (فقط با grant `fs`) | `log`, `fs` | `fs` |
| `tool-shell` | `shell.run` (اجرا با تأیید) | `log`, `process` | `shell` |
| `tool-logs` | `logs.read` (لاگ ساختاریافته، limit پیش‌فرض) | `log` | `logs` |
| `tool-system` | `system.info` (OS، arch، hostname، جداکنندهٔ مسیر) | `log` | `system` |

هر پلاگین: `plugin.toml` + `Cargo.toml` + `src/lib.rs` + `src/abi.rs` +
`.cargo/config.toml` + `.gitignore`، و در workspace members و لیست بیلد WASM
در CI ثبت شده است.

### لایهٔ SDK و host

- **`plugin-sdk`**: چهار متد جدید در `Context` با پیش‌فرض رد
  (`fs`، `exec`، `log_read`، `system_info`)، تایپ‌های `ExecResult`,
  `LogEntry`, `SystemInfo` و `SpawnRequest`/`SpawnResult` بازتعریف شدند؛
  `IMPORTS` به **۱۲** مورد رسید (اعلام `host_fs`, `host_exec`,
  `host_log_read`, `host_system`) و assertion شمارش اصلاح شد.
- **`plugin-sdk::RuntimeServices`**: `log_read` و `system_info` با
  پیش‌فرض رد/خالی اضافه شدند تا runtimeها مجبور به پیاده‌سازی نباشند.
- **`crates/host/src/runtime.rs`**: ثبت import های چهارگانه در
  `WasmInstance` و پیاده‌سازی `host_fs_impl` (read/write با gate
  `allows_fs`)، `host_exec_impl` (gate `Process` + `approve` با hash)،
  `host_log_read_impl` و `host_system_impl`.

### اصلاحات CI پس از اولین اجرای قرمز

اولین push فاز ۷ (`b72513e`) در CI شکست خورد؛ دو مشکل کشف و اصلاح شد:

1. **فرمت** (`cargo fmt --check`): ۶۱ اختلاف در ۱۰ فایل — فرمت‌ها فقط
   محلی بودند و کامیت نشده بودند. کامیت `97f548d` آوردشان.
2. **کامپایل WASM** (`Build WASM plugins`): `tool-fs/src/abi.rs` تایپ
   `LogLevel` را import نکرده بود و `tool-system` یک import بدون استفاده
   (`ExecResult`) با `RUSTFLAGS=-D warnings` خطا می‌شد. **چرا محلی دیده
   نشد؟** `abi.rs` با `#[cfg(target_family = "wasm")]` گیت شده و فقط هنگام
   بیلد برای `wasm32-wasip1` کامپایل می‌شود؛ `cargo check` معمولی هرگز آن را
   نمی‌بیند. کامیت `b635467` اصلاح کرد و از آن به بعد **هر پلاگین WASM با
   `RUSTFLAGS=-D warnings` پیش از پوش** بیلد می‌شود.

## ۳. تست‌ها

| مجموعه | تعداد | چه چیزی را اثبات می‌کند |
|---|---|---|
| `tool-fs` | ۷ | خواندن فایل، نوشتن با base64 و فراخوانی `fs`، ردِ ابزار ناشناخته/JSON ناقص/فیلد غایب، هویت مانیفست و تطابق `plugin.toml` |
| `tool-shell` | ۶ | اجرای `echo hello` از طریق `exec`، ردِ JSON ناقص/بدون `command`/ابزار ناشناخته، تطابق مانیفست |
| `tool-logs` | ۶ | خواندن ورودی‌ها، limit پیش‌فرض، ردِ JSON ناقص/ابزار ناشناخته، تطابق مانیفست |
| `tool-system` | ۴ | برگرداندن `SystemInfo`، ردِ ابزار ناشناخته، تطابق مانیفست |
| `host` (runtime) | ۱۳ | شامل تست‌های WAT برای پل سرویس و چرخهٔ عمر؛ چهار import جدید در همان runtime ثبت می‌شوند |

در CI: `fmt`، `clippy --workspace --all-targets -D warnings`، ساخت هر هفت
WASM (`hello-tool`, `model-openai`, `agent`, `tool-fs`, `tool-shell`,
`tool-logs`, `tool-system`)، `cargo test --workspace`، و گارد kernel.

## ۴. پذیرش

- [x] هر ابزار یک پلاگین مستقل است؛ `plugin.toml` با `provides` خودش
      ثبت شده و با `Plugin::manifest()` در تست تطبیق داده می‌شود.
- [x] نصب/حذف بدون بیلد: پلاگین‌ها فقط `plugin.wasm` + `plugin.toml`
      دارند؛ host آن‌ها را کشف و بدون بازسازی بارگذاری می‌کند.
- [x] gate ها: `fs.write` بدون grant `fs` رد می‌شود، `exec` بدون
      `process`/تأیید رد می‌شود، خواندن در ریشهٔ پروژه آزاد است.
- [x] `cargo fmt --check` و `clippy -D warnings` سبز.
- [x] روی `main` push شده و CI سبز: اجرا
      [51833009343](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51833009343)
      (پس از دو اجرای قرمز اصلاح‌شده: `51717914743` فرمت،
      `51831976727` کامپایل WASM).

## ۵. باقی‌ماندهٔ فاز ۷ و بعد

- **وصله‌شدن به registry ابزار ایجنت**: فعلاً `agent` فقط
  `memory.set`/`memory.get` داخلی دارد؛ برای دیدن ابزارهای این چهار
  پلاگین (و `mcp` فاز ۸) به `host_list_services`/`host_list_tools` یا
  مسیر `provides` نیاز است (باقی‌ماندهٔ فاز ۶ هم همین است).
- **جریان تأیید (approval)**: `host_exec_impl` جای approve را خالی
  گذاشته و به callback بعدی وصل می‌شود؛ پیاده‌سازی UI تأیید در پوستهٔ
  Kotlin می‌آید.
- **دامنهٔ `fs`**: ریشهٔ پروژه از config می‌آید؛ تست‌های مرزی
  (`..`، symlink) در لایهٔ host برای فاز اندروید تقویت شود.
