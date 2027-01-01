# معماری اجرای فرمان و HTTP در rust-ai-shop (PATH C)

این سند جایگزین طراحی قبلیِ Execution Manager با PRoot/rootfs است. مسیر قبلی
کامل حذف شده و پروژه اکنون روی چهار جزء ساده‌تر بنا شده است:

1. **`exec-mgr` با بک‌اند `native`** برای اجرای فرمان روی میزبان و اندروید؛
2. **`tool-shell`** متصل به همان مدیر، با گیت تأیید برای `shell.run`؛
3. **`tool-curl`** به‌عنوان پلاگین WASM جدید که HTTP را از طریق `host_http`
   انجام می‌دهد و برای نوشتن دانلود از `host_fs` استفاده می‌کند.
4. **`tool-git`** به‌عنوان پلاگین WASM که عملیات محلی مخزن را درون‌پردازشی با
   کتابخانهٔ خالص `gix` روی فایل‌سیستم workspace انجام می‌دهد و فقط عملیات
   شبکه‌ای (`clone/fetch/pull/push`) را از طریق `host_exec` (همان `exec-mgr`
   native) اجرا می‌کند.

`tool-fs` بدون تغییر باقی مانده است. هیچ PRoot، rootfs، sidecar اجرایی،
`libproot_rs*`، شبیه‌سازی root یا `apt/apk` در پروژه وجود ندارد.

## ۱. `exec-mgr`

- فقط یک بک‌اند ثبت می‌شود: `NativeBackend` در `crates/exec-mgr/src/native.rs`.
  این بک‌اند از `std::process::Command` استفاده می‌کند و در همهٔ پلتفرم‌ها، از
  جمله اندروید، `available()` آن موفق است.
- فایل‌های `proot.rs`، `rootfs.rs`، `remote.rs` و مثال `rootfs_install.rs` حذف
  شده‌اند؛ وابستگی‌های `flate2`، `sha2` و `tar` نیز از `Cargo.toml` برداشته
  شدند.
- گاردهای عملیاتی حفظ شده‌اند: تایم‌اوت، سقف بایت خروجی هر جریان، کشتن گروه
  فرایند با `process_group(0)`، سقف هم‌زمانی، سیاست `allowed_commands`،
  نشست‌ها/متغیرهای محیطی، فرایندهای پس‌زمینه و لاگ حسابرسی.
- `ExecRequest.backend` فقط `native` یا `auto` را می‌پذیرد؛ `auto` روی همان
  `native` اجرا می‌شود. نام‌های بازنشستهٔ `proot`/`remote` با
  `ExecError::UnknownBackend` رد می‌شوند. `ExecConfig` دیگر فیلد
  `default_backend`، `proot` یا `remote_endpoint` ندارد.
- متغیرهای محیطی باقی‌مانده فقط `AISHOP_EXEC_WORKSPACE` و
  `AISHOP_EXEC_BACKEND` (`native`/`auto`) هستند.
- نگاشت `/workspace` در `cwd` به ریشهٔ workspace میزبان انجام می‌شود و فرار با
  `..` رد می‌شود؛ سایر مسیرهای مطلق بدون تغییر عبور می‌کنند.

### محدودیت‌ها و واقعیت اندروید

- `native` یک **sandbox نیست**: فرمان با همان دسترسی کاربر میزبان (روی اندروید:
  UID و دامنهٔ SELinux برنامه) اجرا می‌شود، درست مثل `std::process::Command`.
- روی اندروید ابزارهای قابل‌دسترس عمدتاً همان appletهای toybox سیستم هستند؛
  root، `chroot`، توزیع لینوکسی، `apt`/`apk` و کتابخانه‌های گلایبک وجود ندارند.
  برخی مسیرها یا syscallها ممکن است توسط SELinux محدود شوند و نتیجه به‌صورت
  خطای فرایند/خروجی برگردد. **toybox معمولاً `git` ندارد**؛ عملیات محلی
  `tool-git` با gix بدون git کار می‌کنند، اما `clone/fetch/pull/push` روی
  دستگاه اندروید بدون باینری git قابل استفاده نیستند.
- `host-android::startServer` هنگام راه‌اندازی
  `ExecConfig::native_only(Some(workspace_path)).build()` را صدا می‌زند. در صورت
  موفقیت مدیر را به روتر می‌دهد؛ در غیر این صورت فقط خطا را لاگ می‌کند. موتور
  WASM اگر `exec_available()` نباشد، `process` را از capabilityها حذف می‌کند
  (fail-closed).
- **تأییدنشده:** این محیط NDK/SDK/دستگاه اندروید ندارد؛ بنابراین کامپایل
  `target_os = "android"`، JNI و اجرای واقعی `shell.run` روی دستگاه آزمایش نشده
  است.

## ۲. گیت تأیید `shell.run`

- `plugins/tool-shell/plugin.toml` خط `write_tools = ["shell.run"]` را دارد.
  ابزار خواندنی `shell.tools.list` گیت نمی‌شود.
- در `crates/host/src/runtime.rs`، تابع `service_tool_requires_approval` برای
  سرویس `shell` و ابزار `shell.run` مقدار `true` برمی‌گرداند؛ پس فراخوانی از
  پل سرویس (`call_service`) با `ApprovalDenied` رد می‌شود.
- از مسیر `POST /call`، گیت عمومی `write_tools` اعمال می‌شود: در حالت `ask`
  درخواست اول `requires_approval` برمی‌گرداند و درخواست دوم با توکن bound به
  همان ورودی اجرا می‌شود؛ در `readonly` اجرا نمی‌شود و در `full` بدون توکن
  اجرا می‌شود. توکن یک‌بارمصرف و ۶۰۰ ثانیه معتبر است.
- هاست دیگر سرویس `shell` را روی اندروید پنهان نمی‌کند؛ در دسترس بودن واقعی به
  وجود مدیر اجرا بستگی دارد. پلاگین هم فهرست ابزارها را روی همهٔ پلتفرم‌ها
  برمی‌گرداند.

## ۳. `tool-curl`

- پلاگین WASM در `plugins/tool-curl`، با مانیفست:
  - `id = "tool-curl"`، `name = "HTTP tools"`، `version = "0.1.0"`؛
  - capabilityها: `log`، `http:*`، `fs:workspace`؛
  - `provides`: `http = 1.0.0`؛
  - `write_tools = ["http.download"]`.
- ابزارها:
  - `http.request` با `url`، `method` اختیاری (`GET`/`POST`/`PUT`/`PATCH`/
    `DELETE`، پیش‌فرض `GET`)، `headers`، `body` یا `body_base64` (اولویت با
    `body_base64`)؛
  - `http.get` و `http.post` که متد را ثابت می‌کنند؛
  - `http.download` با `url`، `path` نسبی workspace و `headers` اختیاری؛
  - `http.tools.list`.
- همهٔ درخواست‌ها از `host_http` میزبان عبور می‌کنند؛ پلاگین سوکت باز نمی‌کند و
  فرایند اجرا نمی‌کند. لایهٔ ABI پاسخ میزبان را از JSON
  `{status, headers, body_base64}` می‌خواند. در خروجی ابزار، پاسخ به JSON با
  `status`، `headers`، `body_encoding` و یکی از `body` (UTF-8) یا
  `body_base64` (باینری) تبدیل می‌شود. سقف بدنهٔ پاسخ در میزبان ۸ MiB است.
- `http.download` فقط پاسخ‌های 2xx را می‌پذیرد؛ برای پاسخ غیر 2xx خطای
  `Host` برمی‌گرداند و هیچ فایلی نمی‌نویسد. برای پاسخ موفق،
  `{"op":"write","path":...,"content_b64":...}` را به `host_fs` می‌فرستد و
  خروجی شامل `status`، `headers`، `path`، `bytes` و پاسخ ذخیره‌سازی
  (`saved`) است. نوشتن واقعی در workspace و enforce کردن `fs:workspace` کار
  میزبان است.
- `http:*` عمداً گسترده است تا ابزار عمومی HTTP کار کند؛ برای محدودکردن دامنه،
  می‌توان grant را در `plugin.toml` به میزبان‌های مشخص محدود کرد. این پلاگین
  از `secrets` استفاده نمی‌کند؛ هدرهای احراز هویت را باید فراخوان در
  `headers` بدهد.
- `http.download` در `write_tools` است، پس از پل سرویس `ApprovalDenied` می‌گیرد
  و از `/call` طبق حالت دسترسی توکن تأیید می‌خواهد. سایر ابزارهای HTTP
  فقط‌خواندنی‌اند.

## ۴. `tool-git`

- پلاگین WASM در `plugins/tool-git` با مانیفست:
  - `id = "tool-git"`، `name = "Git tools"`، `version = "0.1.0"`؛
  - capabilityها: `log`، `process`، `fs:workspace`؛
  - `provides`: `git = 1.0.0`؛
  - `write_tools`: `git.init`، `git.clone`، `git.add`، `git.commit`،
    `git.branch.create`، `git.branch.delete`، `git.branch.switch`، `git.fetch`،
    `git.pull`، `git.push`.
- ابزارهای خواندنی (بدون تأیید از `/call`، اما همچنان نیازمند مخزن workspace):
  - `git.status`؛
  - `git.diff` با `staged`، `stat` و `path` اختیاری؛
  - `git.log` با `limit` (۱ تا ۲۰۰، پیش‌فرض ۲۰) و `path` اختیاری؛
  - `git.show` با `rev` الزامی و `path` اختیاری؛
  - `git.branch.list` و `git.remote.list`؛
  - `git.tools.list` (کشف ابزارها، بدون نیاز به مخزن).
- ابزارهای نوشتنی/شبکه‌ای (در `write_tools`):
  - `git.init` با `default_branch` اختیاری؛
  - `git.clone` با `url` و `depth` اختیاری، همیشه در `.` (ریشهٔ workspace، که
    باید خالی باشد)؛
  - `git.add` با `paths` غیرخالی (حداکثر ۲۰۰)؛
  - `git.commit` با `message` و `all` اختیاری؛
  - `git.branch.create` (`name`، `start_point` اختیاری)،
    `git.branch.delete` (`name`، `force` اختیاری) و `git.branch.switch`
    (`name`)؛
  - `git.fetch` (`remote`، `prune` اختیاری)، `git.pull` (`remote`/`branch`،
    همیشه `--ff-only`) و `git.push` (`remote`/`branch`/`set_upstream`).
- عملیات محلی (`init`، `status`، `diff`، `log`، `show`، `branch.list`،
  `remote.list`، `add`، `commit`، `branch.create/delete/switch`) به‌صورت
  درون‌پردازشی با کتابخانهٔ خالص `gix` (پین‌شده به `=0.87.1`) و روی
  فایل‌سیستم workspace انجام می‌شوند؛ نه باینری git لازم دارند و نه
  زیرفرایند اجرا می‌کنند. فقط `git.clone`، `git.fetch`، `git.pull` و
  `git.push` با `Context::exec("git", args, Some("/workspace"))` اجرا
  می‌شوند؛ پلاگین shell اجرا نمی‌کند و آرگومان‌ها را به‌صورت آرایهٔ مستقل
  می‌دهد. خروجی هر فراخوانی (حتی status غیرصفر) JSON با `status`، `stdout` و
  `stderr` است.
- پیش از هر دستور به‌جز `git.init`/`git.clone`، پلاگین وجود `.git` در خود
  workspace را بررسی می‌کند و اگر workspace مخزن نباشد خطای `Host` می‌دهد و
  هیچ عملیاتی اجرا نمی‌کند؛ این کار مانع دستکاری تصادفی مخزن والدِ workspace
  می‌شود.
- اعتبارسنجی ورودی‌ها: مسیرها باید نسبی و بدون `..`، `//`، `\`، کاراکتر کنترلی،
  مسیر مطلق یا pathspec magic (`:`...) باشند؛ نام branch/ref و revision فقط
  کاراکترهای محدود و غیرگزینه‌ای دارند؛ نام remote ساده است؛ URL کلون فقط
  `https`/`http`/`ssh`/`git` یا scp-like `user@host:path` است و `file://`،
  مسیر محلی و remote-helper (`ext::`) رد می‌شوند؛ پیام commit خالی یا بیش از
  ۶۴ KiB یا دارای NUL نیست. `depth` بین ۱ و ۱۰۰۰ و `limit` بین ۱ و ۲۰۰ است.
- لایهٔ ABI برای `host_exec` (فقط `clone/fetch/pull/push`) این متغیرها را
  تنظیم می‌کند: `GIT_TERMINAL_PROMPT=0`، `GIT_PAGER=cat`، `PAGER=cat`،
  `GIT_EDITOR=true`. تایم‌اوت دستورهای شبکه‌ای ۶۰۰ ثانیه و سقف هر جریان
  خروجی ۲۵۶ KiB است؛ سقف‌ها و گروه فرایند در `exec-mgr` اعمال می‌شوند.
- در `service_tool_requires_approval`، سرویس `git` فقط برای فهرست خواندنی
  (`git.status`، `git.diff`، `git.log`، `git.show`، `git.branch.list`،
  `git.remote.list`، `git.tools.list`) `false` می‌دهد و هر ابزار `git.*` دیگر
  fail-closed با `ApprovalDenied` رد می‌شود. از `/call`، ابزارهای نوشتنی
  `write_tools` توکن دومرحله‌ای می‌خواهند.
- **وابستگی به CLI فقط برای شبکه:** مسیر محلی کاملاً WASM/کتابخانه‌ای است و
  روی اندروید stock هم که toybox معمولاً git ندارد کار می‌کند؛ اما
  `clone/fetch/pull/push` همچنان در PATH فرایند فرزند به دنبال `git` می‌گردند
  و بدون باینری سازگار خطای host می‌دهند. در مسیر شبکه‌ای، hookها، filterها،
  aliasها و credential helperهای git میزبان می‌توانند اجرا شوند و پلاگین آن‌ها
  را غیرفعال نمی‌کند. محدودیت‌های مسیر gix: هوک‌ها/filterها اجرا نمی‌شوند،
  `checkout` ساده است (submodule پشتیبانی نمی‌شود) و `git.diff` یک diff خطی
  ساده تولید می‌کند؛ merge/rebase پوشش داده نمی‌شود.

## ۵. `tool-fs`

این پلاگین و `crates/host/src/workspace.rs` در این تغییر دست نخورده‌اند:
عملیات فایل از طریق `host_fs` و محدود به workspace است و `write_tools` آن همان
ابزارهای تغییردهندهٔ قبلی را گیت می‌کند.

## ۶. اعتبارسنجی انجام‌شده

- `cargo test -p exec-mgr`: ۲۱ تست + ۱ doctest موفق.
- `cargo test -p tool-curl`: ۱۱ تست موفق.
- `cd plugins/tool-curl && cargo build --target wasm32-wasip1 --release`: موفق
  (`tool_curl.wasm` ساخته شد).
- `cargo test -p tool-git`: ۱۲ تست موفق، شامل round-trip واقعی
  `gix::init → add → commit → status/log/branch` بدون نیاز به باینری `git`.
- `cargo build -p tool-git --target wasm32-wasip1 --release` (و نیز از داخل
  `plugins/tool-git`): موفق (`tool_git.wasm` ساخته شد).
- `cargo test -p plugin-sdk -p wasm-engine -p tool-shell -p host-android`: موفق
  (۲۸ تست + ۱ doctest برای `plugin-sdk`، ۱۷ تست `wasm-engine`، ۸ تست
  `tool-shell` و ۵ تست `host-android`).
- `cargo check -p host --all-targets`، `cargo clippy` با `-D warnings` روی
  crateهای تغییریافته و `host`، `cargo fmt --all -- --check` و
  `git diff --check`: موفق.

### تأییدنشده‌ها

- کامپایل هدف `aarch64-linux-android`، linkage جنی/کاتلین و اجرای واقعی روی
  دستگاه اندروید؛
- هر نوع تست شبکه‌ای واقعی `tool-curl`؛ تست‌های واحد فقط قرارداد `Context::http`
  و `Context::fs_request` را با context جعلی می‌سنجند؛
- بارگذاری end-to-end پلاگین `tool-git` به‌صورت wasm در میزبان و اجرای آن روی
  دستگاه/اندروید (تست round-trip با `gix` داخل همین crate انجام شد، نه از
  داخل ماژول wasm؛ عملیات شبکه‌ای همچنان به باینری git میزبان نیاز دارند)؛
- تست‌های crate میزبان (`cargo test -p host`) به‌دلیل هزینه/محدودیت محیط اجرا
  نشده‌اند؛ فقط `cargo check -p host --all-targets` انجام شده است.
