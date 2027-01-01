# معماری اجرای فرمان در rust-ai-shop: Execution Manager و PRoot

> وضعیت سند: تحقیق + نمونهٔ اولیهٔ پیاده‌سازی‌شده. تاریخ اندازه‌گیری‌ها: ۲۰۲۷-۰۱-۰۱ (میلادی). هرچه در این سند «اندازه‌گیری‌شده» علامت خورده واقعاً در همین محیط اجرا و مشاهده شده است؛ هرچه «تأییدنشده» است صریحاً همان‌طور علامت خورده و نباید به‌عنوان قابلیت آماده به کاربر وعده داده شود.

---

## ۱. خلاصهٔ اجرایی

- در این تغییر، یک crate مستقل به نام `exec-mgr` (پوشهٔ `crates/exec-mgr`) ساخته شد که «Execution Manager» است: یک API واحد برای اجرای فرمان با بک‌اندهای قابل تعویض (`native`، `proot`، `remote`)، مدیریت RootFS، مدیریت نشست و فرایند پس‌زمینه، محدودیت زمان/حجم خروجی، سیاست فرمان مجاز، محدودیت هم‌زمانی و لاگ حسابرسی. این crate هیچ وابستگی‌ای به Agent، Plugin SDK یا Wasmtime ندارد.
- بک‌اند `proot` روی دودویی جانبی (sidecar) پروژهٔ `localdesktop/proot-rs` نسخهٔ ۰٫۲٫۰ تکیه دارد که با مجوز GPL-3.0-or-later منتشر شده است. برای همین به‌جای لینک‌کردن کتابخانه‌ای، دو فایل جدا (`libproot_rs.so` و `libproot_rs_loader.so`) در نظر گرفته شده‌اند تا مجوز GPL به کل برنامه سرریز نکند (توجه: تعهدات توزیع GPL برای خود فایل‌ها باقی است).
- مسیر `host_exec` در WASM Engine دیگر مستقیماً `std::process::Command` اجرا نمی‌کند؛ درخواست JSON را به `RuntimeServices::exec_request` می‌دهد و میزبان آن را به Execution Manager می‌رساند. اگر میزبان مدیر اجرا نداشته باشد، یا روی اندروید RootFS/دیگر شرایط فراهم نباشد، قابلیت `process` از grants حذف می‌شود و فرمان‌ها با خطای مجوز رد می‌شوند.
- `tool-shell` دیگر در اندروید فهرست ابزارهای خود را خالی نمی‌کند؛ تصمیم نمایش یا پنهان‌کردن نقش `shell` در کاتالوگ به میزبان سپرده شده است.
- روی اندروید، `host-android` یک مدیر اجرای PRoot را از روی مسیرهای `filesDir` می‌سازد و به مسیر بارگذاری روتر می‌دهد. این بخش **کامپایل و تست نشده** است چون در این محیط NDK/SDK اندروید وجود ندارد؛ فقط بخش‌های غیر JNI آن با `cargo check/clippy` و یک تست واحد روی میزبان بررسی شده‌اند.
- تست‌های واقعیِ اجراشده: `exec-mgr` (۳۶ تست + ۱ doctest)، `plugin-sdk` (۲۷)، `wasm-engine` (۱۷)، `host-android` (۶)، `tool-shell` (۸)، و clippy سخت‌گیرانه روی شش crate. نصب واقعی آرشیو Alpine از طریق `RootfsManager` هم انجام و تأیید شد.
- **تأییدنشده‌های مهم:** اجرای واقعی PRoot (به‌دلیل محدودیت‌های محیط sandbox تودرتو)، بسته‌بندی اندروید (jniLibs/Kotlin/NDK)، تست‌های crate میزبان (`host`)، دانلود خودکار RootFS در اولین اجرا، و هر نوع تست روی دستگاه واقعی. جزئیات در بخش‌های ۱۰ و ۱۳ آمده است.

---

## ۲. ممیزی مخزن: چه بود و چه کم بود

وضعیت مخزن پیش از این تغییر (بر پایهٔ بررسی کد در `47d4a84`):

| بخش | وضعیت قبلی |
| --- | --- |
| `crates/wasm-engine` | پانزده تابع میزبان extism-compatible؛ `host_exec_impl` درخواست `{command, args, cwd}` را می‌گرفت و مستقیماً `std::process::Command::new(...).args(...).current_dir(...).output()` اجرا می‌کرد؛ بدون timeout، بدون سقف خروجی، بدون گروه فرایند، بدون بک‌اند جایگزین. |
| `crates/wasm-engine/src/host.rs` | تابع `granted()` روی اندروید هر درخواست `Capability::Process` را همیشه رد می‌کرد (بدون استثنا). `host_spawn` هیچ‌گاه موفق نمی‌شود و پس از تأیید کاربر خطای «approved but no executor configured» می‌دهد. |
| `crates/plugin-sdk` | `Context::exec(command, args, cwd)` وجود داشت، اما `RuntimeServices` هیچ متدی برای اجرای فرمان نداشت. |
| `crates/host` | `BuiltinsServices` سرویس‌های log/kv/secrets/http/fs/ui/bridge را داشت؛ هیچ مدیری برای اجرای فرمان نداشت. `PluginRouter::load_all_with_ui_and_workspace` سرویس‌ها را می‌ساخت. |
| `crates/host-android` | JNI `startServer` روتر را با `load_all_with_ui_and_workspace` بالا می‌آورد؛ هیچ تنظیم یا مسیری برای RootFS/PRoot نداشت. |
| `plugins/tool-shell` | `shell.run` را از طریق `Context::exec` اجرا می‌کرد؛ در `tools_list` اگر `system_info().os == "android"` بود فهرست خالی برمی‌گرداند. manifest آن `write_tools` ندارد. |
| `crates/host/src/runtime.rs::service_tool_requires_approval` | فقط نوشتن‌های `storage`، `ui.apply/rollback`، عملیات مدیریت افزونه و نوشتن‌های `fs` را مسدود می‌کرد؛ هیچ بازویی برای `shell` نداشت. |
| مدیریت RootFS | وجود نداشت: نه تأیید checksum، نه استخراج امن، نه نسخه‌بندی/فعال‌سازی، نه بررسی سلامت. |
| تست‌ها | `host_exec` هیچ تست واحدی نداشت. |

نتیجهٔ ممیزی: قطعات WASM/افزونه/روتر آماده بودند، اما «اجرای فرمان» یک قابلیت پراکنده و بدون مالک مشخص بود که مستقیم در تابع میزبان WASM جا گرفته بود و روی اندروید عملاً بسته بود. جای خالی اصلی: یک لایهٔ مستقل با API تمیز، بک‌اند جایگزین‌پذیر، مدیریت RootFS، و سیاست امنیتی/محدودیت‌ها.

---

## ۳. تحقیق عمیق دربارهٔ `proot-rs`

منبع: `https://github.com/localdesktop/proot-rs` (کلون محلی در `/tmp/opencode/proot-rs`).

### ۳٫۱ واقعیت‌های مخزن (بررسی‌شده)

- نسخهٔ crate: `0.2.0`؛ مجوز: `GPL-3.0-or-later`.
- تاریخ فقط یک کامیت در شاخهٔ اصلی: `f94cf51` با تاریخ ۲۰۲۶-۱۲-۲۴؛ در زمان بررسی ۰ ستاره؛ بدون تست و بدون CI.
- اندازه: ۵۰ فایل `.rs` در `src/` با مجموع ۱۲٬۹۱۷ خط (اندازه‌گیری‌شده با `find src -name '*.rs' | xargs cat | wc -l`).
- تنها وابستگی: `libc`. پروفایل release: `panic=abort`، `opt-level=3`، LTO و strip.
- پلتفرم هدف: لینوکس/اندروید `aarch64`. (در `Cargo.toml`/مستندات به‌عنوان پروژهٔ arm64 معرفی شده است.)

### ۳٫۲ معماری

- `proot-rs` از دو جزء تشکیل شده: **tracer** (دودویی اصلی که با `ptrace` فرایندهای مهمان را دنبال و syscallهای مسیر/شناسه را ترجمه می‌کند) و **loader** (یک کتابخانهٔ کوچک استاتیک که با متغیر محیطی `PROOT_LOADER` به فرایند مهمان تزریق می‌شود).
- افزونه‌های همیشه‌فعال (طبق `config.rs` و مستندات پروژه): `fake_id0` (نمایش uid 0 درون مهمان)، `link2symlink`، `sysvipc`، `kompat`، `ioctl`، `android`، `hidden_files` و پشتیبانی GPU.
- شتاب‌دهی با seccomp: tracer می‌تواند filter نصب کند و syscallهای امن را بدون توقف ptrace عبور دهد؛ با `PROOT_NO_SECCOMP` (یا `PROOT_NO_SECCOMP=1`) می‌توان آن را خاموش کرد. متغیرهای محیطی شناخته‌شده: `PROOT_LOADER`، `PROOT_TMP_DIR`، `PROOT_VERBOSE` (۱ تا ۳)، `PROOT_NO_SECCOMP`.
- محدودیت‌های مستندشدهٔ خود پروژه: فقط arm64؛ `strace`/`gdb` درون مهمان کار نمی‌کنند؛ hard linkها به symlink تبدیل می‌شوند؛ **PRoot یک sandbox امنیتی نیست**؛ خروج اولین فرایند مهمان همهٔ فرایندهای دیگر را می‌کشد؛ در اندروید دودویی‌ها باید درون APK ارسال شوند (`lib*.so` + `PROOT_LOADER`).

### ۳٫۳ رابط خط فرمان و رابط کتابخانه‌ای

خط فرمان (از `src/config.rs`):

```text
proot-rs -r ROOTFS [--bind=HOST[:GUEST]]... [-w CWD] [--] COMMAND [ARG]...
```

نکات تأییدشده در کد:

- مشخصهٔ bind در **اولین `:`** شکسته می‌شود؛ مسیر میزبان canonicalize می‌شود؛ میزبان bind ناموجود فقط هشدار می‌دهد و حذف می‌شود؛ مسیر مهمان نسبت به cwd نرمال می‌شود. **هیچ گزینه‌ای برای bind فقط‌خواندنی وجود ندارد.**
- ترتیب bindها مهم است: در صورت هم‌پوشانی، bindهای بعدی برنده‌اند.
- loader پیش‌فرض: `$PROOT_LOADER` وگرنه فایل کنار tracer با نام `proot-rs-loader` یا `libproot_rs_loader.so`.
- tracer **محیط خودش** را (`std::env::vars_os()`) به مهمان ارث می‌دهد؛ هیچ گزینه‌ای برای env، timeout، ریدایرکت خروجی، PTY یا نشست وجود ندارد.
- دستور پیش‌فرض اگر داده نشود `/bin/sh` است.

رابط کتابخانه‌ای:

```rust
proot_rs::Config::from_args(Vec<OsString>) -> Result<Config, String>
proot_rs::run(cfg: Config) -> i32
```

همین دو تابع عمومی‌اند؛ پیکربندی از `std::env` سراسری خوانده می‌شود (`PROOT_LOADER`، `PROOT_TMP_DIR` و...). بنابراین استفادهٔ کتابخانه‌ای درون‌فرایندی نیازمند دست‌کاری متغیرهای محیطی سراسری (ناسازگار با چند نشست هم‌زمان) و همچنین آلوده‌کردن کل دودویی میزبان به مجوز GPL است.

### ۳٫۴ تصمیم: کتابخانه یا sidecar؟

**sidecar انتخاب شد**، به سه دلیل:

1. **مجوز:** `proot-rs` تحت GPL-3.0-or-later است؛ جدا نگه‌داشتن آن به‌صورت دودویی مستقل، پروژهٔ Apache-2.0 را از سرایت مجوز دور نگه می‌دارد. با این حال توزیع دودویی‌های GPL در APK همچنان تعهدات GPL (از جمله ارائهٔ متن مجوز و کد منبع متناظر) دارد و باید با حقوقی/توزیع هماهنگ شود.
2. **ناسازگاری با کتابخانه:** وابستگی به متغیرهای محیطی سراسری و مدل «یک tracer برای هر فرمان» با یک سرور چندنشستی هم‌زمان سازگار نیست.
3. **مرزبندی:** tracer می‌تواند به‌صورت `libproot_rs.so` و loader به‌صورت `libproot_rs_loader.so` بسته‌بندی شود و میزبان فقط argv/env را می‌سازد.

### ۳٫۵ ساخت محلی (اندازه‌گیری‌شده)

- ساخت با هدف میزبان `aarch64-unknown-linux-gnu` (گلایبک) در همین محیط:

| فایل | اندازه (بایت) | نوع |
| --- | --- | --- |
| `target/release/proot-rs` (tracer) | ۵۹۴٬۷۳۶ | PIE پویا با مفسر `/lib/ld-linux-aarch64.so.1` (گلایبک) |
| `target/release/proot-rs-loader` | ۶۶٬۳۱۲ | استاتیک strip‌شده |

- **مهم:** این tracer گلایبکی است و روی اندروید (bionic) اجرا نمی‌شود. برای اندروید باید با NDK برای هدف `aarch64-linux-android` کراس‌کامپایل شود (یا loader/tracer با لینک استاتیک bionic ساخته شود). این کار در این محیط **تأییدنشده** است چون NDK در دسترس نیست.

---

## ۴. مدیریت RootFS

### ۴٫۱ طرح `aishop-rootfs/1`

```text
<base>/
  current                      # شناسهٔ RootFS فعال (متن، جایگزینی اتمیک)
  roots/
    <id>/                      # درخت RootFS استخراج‌شده
    <id>.json                  # manifest (sha256، اندازه‌ها، تعداد ورودی‌ها، ابزارها)
  staging/                     # استخراج/دانلود در جریان
```

پیاده‌سازی در `crates/exec-mgr/src/rootfs.rs`:

- `RootfsManager::new(base)` و متدهای `install_from_archive`، `install_from_url`، `verify`، `activate`، `manifest`، `current_id`/`current_path`، `installed`، `root_dir`، `base`، `status/health` (از طریق `health_of`).
- **نصب مرحله‌ای:** تأیید sha256 به‌صورت جریانی روی آرشیو، استخراج در `staging/`، بررسی سلامت در staging، سپس `rename` به `roots/<id>`، نوشتن manifest با فایل موقت + rename، و در صورت `mark_current` نوشتن اتمیک `current`. در هر خطا چیزی در `roots/` قابل مشاهده نمی‌ماند.
- **نصب تکرارشونده (idempotent):** اگر `id` با همان sha256 نصب شده باشد، همان manifest برگردانده می‌شود و فقط `mark_current` اعمال می‌شود؛ عدم تطابق sha256 با نصب موجود → `Conflict`؛ وجود پوشه بدون manifest → `Conflict`؛ manifest بدون درخت → رکورد کهنه پاک و نصب از نو انجام می‌شود.
- **محدودیت‌های استخراج:** حداکثر ۱ GiB مجموع اندازهٔ هدرها، حداکثر ۲۰۰٬۰۰۰ ورودی؛ فقط انواع Regular/Directory/Symlink/Hardlink؛ رد مؤلفه‌های `..`، ریشه و prefix؛ رد هدف hardlink خارج از مقصد؛ نتیجهٔ `false` از `unpack_in` به‌عنوان آرشیو خصمانه تلقی می‌شود.
- **سلامت (`health_of`):** الزامی‌ها: وجود `etc/os-release`، پوشهٔ `bin`، وجود `bin/sh` یا `bin/busybox`، و پوشهٔ `lib` یا `usr/lib`. ابزارهای اختیاری تشخیص‌داده‌شده: `sh`، `bash`، `git`، `curl`، `wget`، `apk` (بر اساس وجود فایل).
- **`resolve_rootfs(base)`:** اگر `<base>/current` وجود داشته باشد، از Managed layout می‌خواند؛ وگرنه اگر `etc/os-release` یا پوشهٔ `bin/` باشد، خود `base` را به‌عنوان RootFS ساده می‌پذیرد؛ در غیر این صورت خطا.
- **`validate_id`:** ۱ تا ۶۴ نویسه از `A-Za-z0-9._-` و شروع با حرف/رقم؛ از هرگونه traversal در نام پوشه جلوگیری می‌کند.
- **`Fetcher` trait:** انتزاع دانلود؛ `install_from_url` فایل را در `staging/` می‌گیرد و پس از نصب پاک می‌کند. **پیاده‌سازی HTTP/HTTPS در میزبان و دانلود خودکار اولین اجرا هنوز سیم‌کشی نشده است** (فقط trait و تست با fetcher جعلی).

### ۴٫۲ RootFS پایه: Alpine minirootfs

- منبع: `https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/alpine-minirootfs-3.25.1-aarch64.tar.gz`
- اندازهٔ آرشیو: **۴٬۰۴۸٬۱۳۱ بایت (۳٫۸۶ MiB)**.
- sha256: `ec3045bc27d4fdb0a6f4405f7f8a71058477832225c03f853f062e949d442964` — با فایل `latest-releases.yaml` بالادست مطابقت داده شد.
- محتوای استخراج‌شده: ۵۲۰ ورودی tar (شامل پوشه‌ها)، ۸۳ فایل معمولی، ۱۶ بسته؛ BusyBox 1.38.0 و apk-tools 3.0.12.
- ابزارهای تشخیص‌داده‌شده در حالت حداقلی: `sh`، `wget`، `apk` (bash/git/curl در minirootfs نیستند).
- دلیل انتخاب: کوچک، musl، بدون systemd و سازگار با اجرا از طریق loader بومی musl در آزمون‌های میزبان.

### ۴٫۳ نصب واقعی از طریق `RootfsManager` (اندازه‌گیری‌شده)

با مثال `cargo run -p exec-mgr --example rootfs_install -- install <base> <archive> alpine-3.25.1 3.25.1 <sha256>`:

```text
installed id=alpine-3.25.1 layout=aishop-rootfs/1 sha256=ec3045...2964
archive_bytes=4048131 unpacked_bytes=8652431 entries=520 tools=[sh,wget,apk]
health ok=true checks=[os-release:ok,bin:ok,shell:ok,lib:ok]
current=Some("alpine-3.25.1")
```

- `unpacked_bytes` در manifest = مجموع اندازهٔ فایل‌های منظم: **۸٬۶۵۲٬۴۳۱ بایت**؛ اندازهٔ درخت روی دیسک (`du -sb`): **۸٬۶۵۷٬۳۸۶ بایت** (≈۸٫۲۶ MiB).
- این آزمون فقط **مدیریت RootFS** را تأیید می‌کند، نه اجرای PRoot.

### ۴٫۴ بسته‌های اختیاری و اندازه

در آزمایش جداگانه روی `alpine2` (استخراج + نصب `bash git curl wget` با `apk` از طریق loader musl مهمان و `--root`/`--usermode`/`--force-no-chroot`):

- اندازه پس از نصب (بدون `/proc`، `/dev`، `/sys`): **۲۷٬۷۰۷٬۳۱۹ بایت (۲۶٫۴۲ MiB)**؛ `du -x` معادل ۲۸٬۰۹۶ KiB.
- ابزارهای آزموده‌شده از طریق loader musl: `bash 5.3.9`، `git 2.56.1` (`init/add/commit/status/log` کار کردند)، `curl 8.24.0` (با `-q`)، `wget 1.25.0` (HTTPS)، `busybox nslookup` → `github.com`.
- **قید مهم:** در آن محیط، اسکریپت‌های post-install و نوشتن پایگاه دادهٔ apk خطا دادند (`chroot: Function not implemented`، `execve: No such file or directory`) و پایگاه دادهٔ apk ناسازگار ماند، هرچند فایل‌ها نصب شدند (۳۴ بسته). پس این عدد «اندازهٔ تقریبی با ابزارها» است، نه یک RootFS تمیز تأییدشده. افزودن بسته‌ها باید **درون PRoot واقعی روی دستگاه** آزمایش شود یا از قبل در یک لایهٔ آماده توزیع شود.

### ۴٫۵ گزینه‌های تحویل RootFS به دستگاه

| گزینه | مزیت | عیب | وضعیت |
| --- | --- | --- | --- |
| قرار دادن در APK | آفلاین، بدون دانلود | APK را چند مگابایت بزرگ‌تر می‌کند؛ به‌روزرسانی سخت | توصیه نمی‌شود |
| دانلود در اولین اجرا با HTTPS + sha256 پین‌شده | APK کوچک؛ به‌روزرسانی آسان | نیاز به UI/CLI نصب و مدیریت خطا | `RootfsManager` آماده است؛ سیم‌کشی میزبان انجام نشده |
| کپی دستی با adb به `filesDir/rootfs` | ساده برای توسعه | تجربهٔ کاربر عادی نیست | پشتیبانی می‌شود (layout مدیریت‌شده) |

---

## ۵. معماری Execution Manager

### ۵٫۱ نقشهٔ ماژول‌ها (`crates/exec-mgr/src`)

| ماژول | مسئولیت |
| --- | --- |
| `types.rs` | `ExecRequest`، `ExecResult`، `ExecOutcome`، `ExecError`، `ResolvedLimits`، `validate_session_id` و ثابت‌های محدودیت. |
| `backend.rs` | traitهای `ExecutionBackend` و `RunningProcess`، ساختار `ProcessKiller`. |
| `process.rs` | اجرای فرزند در گروه فرایند مستقل، خواندن موازی stdout/stderr روی نخ‌ها، سقف خروجی با پرچم برش، مهلت زمانی، kill گروه، reap و پاک‌کردن PID. |
| `native.rs` | بک‌اند میزبان (فقط دسکتاپ/تست)، نگاشت `/workspace` به پوشهٔ فضای کاری. |
| `proot.rs` | بک‌اند PRoot، `ProotConfig` (خواندن `AISHOP_EXEC_*`)، `ProotInvocation`، `Bind`، `standard_binds`، `default_guest_env`. |
| `rootfs.rs` | `RootfsManager`، `RootfsSpec`، `RootfsManifest`، `RootfsHealth`، `health_of`، `resolve_rootfs`، `Fetcher`. |
| `remote.rs` | `RemoteBackend` جایگزین (placeholder) برای میزبان اوبونتو راه دور. |
| `manager.rs` | `ExecutionManager`، `ExecConfig`، `ExecPolicy`، `SessionSpec`/`SessionInfo`، `ProcessStatus`، `AuditEntry`، `BackendStatus`. |
| `lib.rs` | اعلان ماژول‌ها و re-exportها + مثال doctest. |
| `examples/rootfs_install.rs` | ابزار کوچک نصب/بررسی RootFS (فیچر اضافه، نه وابستگی). |

وابستگی‌ها: `flate2 1.1.11`، `libc 0.2.192`، `serde`، `serde_json`، `sha2 0.11.0`، `tar 0.4.47`، `thiserror`؛ dev: `tempfile 3.27.0`. هیچ وابستگی به `wasmtime`، `kernel`، `plugin-sdk` یا Agent ندارد.

### ۵٫۲ API اصلی

- **`ExecRequest`** (serde، سازگار با شکل قدیمی `{command, args, cwd}`):
  - `command: String` (نام برنامه یا مسیر؛ هیچ expansion شل انجام نمی‌شود)
  - `args: Vec<String>` (هر آرگومان دقیقاً یک عضو)
  - `cwd: Option<String>` (معنایش به بک‌اند بستگی دارد: native = مسیر میزبان با ترجمهٔ `/workspace`؛ proot = مسیر مطلق درون مهمان)
  - `env: BTreeMap<String,String>`، `clear_env: bool`
  - `timeout_ms: Option<u64>`، `max_output_bytes: Option<usize>`
  - `backend: Option<String>` (`native | proot | remote | auto`)، `session_id: Option<String>`
- **محدودیت‌ها:** پیش‌فرض timeout = ۳۰٬۰۰۰ms، سقف timeout = ۳٬۶۰۰٬۰۰۰ms (۱ ساعت)؛ پیش‌فرض خروجی = ۶۴KiB برای هر جریان، سقف = ۴MiB برای هر جریان. مقادیر بیرون از بازه یا صفر → `InvalidRequest`.
- **`ExecResult`:** `backend`، `command`، `exit_code`، `signal`، `stdout`/`stderr` (بایت)، `stdout_truncated`/`stderr_truncated`، `timed_out`، `duration_ms`، `session_id`.
- **`ExecError` و `kind()`:** `InvalidRequest`، `UnknownBackend`، `Unavailable{backend,reason}`، `Denied(command)`، `Busy`، `ProcessNotFound(u64)`، `SessionNotFound(String)`، `Spawn{command,source}`، `Backend(String)`.
- **`ExecutionBackend`:** `name() -> &'static str`، `available() -> Result<(), String>`، `spawn(&ExecRequest, &ResolvedLimits) -> Result<Box<dyn RunningProcess>, ExecError>`.
- **`RunningProcess`:** `pid()`، `kill()`، `wait(Box<Self>, Option<Duration>) -> Result<ExecOutcome, ExecError>`.

### ۵٫۳ `ExecutionManager`

`ExecutionManager` با `Arc` داخلی، کپی‌شدنش ارزان است. متدها:

- ساخت: `ExecutionManager::new(ExecConfig)`، `ExecutionManager::from_env(Option<&Path>)`.
- اجرا: `execute(ExecRequest) -> Result<ExecResult, ExecError>` (همگام، تا پایان یا timeout) و `start(ExecRequest) -> Result<u64, ExecError>` (پس‌زمینه با شناسهٔ مدیریتی).
- فرایندها: `process_status(id)`، `process_result(id)`، `list_processes()`، `kill_process(id) -> Result<bool, ExecError>` (true اگر سیگنال فرستاده شد، false اگر تمام شده بود)، `remove_process(id)` (فقط پس از پایان؛ در حال اجرا → خطا).
- نشست‌ها: `open_session(SessionSpec)`، `session(id)`، `list_sessions()`، `close_session(id)` (نشست را حذف و فرایندهای پس‌زمینهٔ در حال اجرای آن را می‌کشد؛ تعداد سیگنال‌ها را برمی‌گرداند).
- وضعیت/حسابرسی: `backend_names()`، `backend_status()`، `default_backend()`، `has_available_backend()`، `workspace()`، `audit_log()`.

### ۵٫۴ گردش یک درخواست (`execute`/`start`)

1. اعتبارسنجی `session_id`؛ نشست در صورت نبود به‌صورت تنبل (lazy) ساخته می‌شود.
2. اعمال پیش‌فرض‌های نشست: `backend` (اگر درخواست `None` یا `auto` باشد)، `cwd` (اگر درخواست نداشته باشد)، و `env` نشست زیر `env` درخواست (درخواست برنده است).
3. حل و اعتبارسنجی محدودیت‌ها → `ResolvedLimits { timeout, max_output }`.
4. اعمال `allowed_commands` (در صورت وجود): تطابق نام کامل یا basename؛ عدم تطابق → `Denied`.
5. انتخاب بک‌اند: `auto`/خالی → `default_backend`؛ در غیر این صورت نام درخواستی → اگر ثبت نشده باشد `UnknownBackend`.
6. بررسی `available()` بک‌اند در همان لحظه → در صورت خطا `Unavailable{backend, reason}`.
7. گرفتن سهمیهٔ هم‌زمانی (پیش‌فرض `max_concurrent = 8`) با `compare_exchange`؛ پر بودن → `Busy`.
8. `spawn` و انتظار با timeout؛ نتیجه یا خطا در `ExecResult`/`ExecError`؛ در هر دو حالت یک رکورد حسابرسی نوشته می‌شود و سهمیه با RAII آزاد می‌شود.

نکتهٔ پس‌زمینه: نخ کارگر تا پایان عمر کار، سهمیه را نگه می‌دارد؛ اگر ساخت نخ شکست بخورد، فرایند کشته و reap می‌شود و رکورد حذف می‌گردد. `ProcessEntry` تا زمان پایان، `ProcessKiller` (PID گروه) را نگه می‌دارد.

### ۵٫۵ نشست‌ها، فرایندها، محیط و آمادگی برای NodeManager

- **نشست‌ها:** یک نشست فعلاً فقط `backend`، `cwd`، `env` و زمان ساخت را نگه می‌دارد؛ «مدیر نشست» یک ساختار سبک درون همین مدیر است نه سرویس جدا. بستن نشست فرایندهای پس‌زمینهٔ همان نشست را می‌کشد؛ درخواست بعدی با همان شناسه نشست تازه می‌سازد.
- **فرایندها:** «مدیر فرایند» رجیستری درون‌حافظه‌ای با شناسهٔ داخلی (نه PID خام)، PID گروه در حال اجرا، وضعیت `running/exited/failed`، کد خروج/سیگنال/timeout/مدت و خطا است. `list_processes` مرتب بر اساس شناسه است. رکوردهای تمام‌شده تا `remove_process` می‌مانند.
- **محیط:** هر بک‌اند محیط پایهٔ خود را دارد (PRoot: `PATH`، `HOME=/root`، `TERM=dumb`، `LANG=C.UTF-8`، `TMPDIR=/tmp`)؛ `env` درخواست روی آن می‌نشیند؛ `clear_env` از محیط خالی شروع می‌کند؛ کلیدهای با پیشوند `PROOT_` در env درخواست رد می‌شوند تا مهمان نتواند کنترل‌های tracer را بازنویسی کند.
- **NodeManager:** در این مرحله کلاس جداگانه‌ای به نام NodeManager ساخته نشده است. در طراحی فعلی، `ExecutionBackend` و `ExecConfig` نقطهٔ اتصال آینده‌اند: یک NodeManager می‌تواند به‌ازای هر گره/دستگاه یک `ExecutionManager` (یا بک‌اند) نگه دارد و انتخاب گره را پیش از صدا زدن `execute` انجام دهد. بک‌اند `remote` جای خالی این مسیر است.

---

## ۶. بک‌اندها و مسیریابی

### ۶٫۱ بک‌اند `native` (دسکتاپ/تست)

- `NativeBackend::available()` روی اندروید خطا می‌دهد (`cfg!(target_os = "android")`) و در `ExecConfig::build` نیز بک‌اند native روی اندروید ثبت نمی‌شود؛ همچنین `AISHOP_EXEC_BACKEND=native` روی اندروید در `from_env` رد می‌شود.
- `cwd`: اگر `None` باشد پوشهٔ فضای کاری (در صورت تنظیم)؛ مسیر `/workspace` یا `/workspace/...` به ریشهٔ فضای کاری میزبان نگاشت می‌شود؛ مؤلفه‌های `..`، ریشه و prefix در بخش نگاشت‌شده رد می‌شوند. مسیرهای دیگر بدون تغییر عبور می‌کنند (چون فقط دسکتاپ است).
- env درخواست مستقیماً روی محیط فرایند؛ `env_clear` در صورت `clear_env`.
- اجرا با همان `spawn_with_capture` مشترک (گروه فرایند، سقف خروجی، timeout).
- **این بک‌اند sandbox نیست**؛ دسترسی‌اش همان دسترسی کاربر میزبان است، اما حالا محدودیت زمان/خروجی/گروه فرایند دارد.

### ۶٫۲ بک‌اند `proot`

- `ProotConfig` از محیط خوانده می‌شود:
  - `AISHOP_EXEC_ROOTFS` (الزامی برای PRoot)
  - `AISHOP_EXEC_PROOT_TRACER` (الزامی؛ مسیر فایل tracer)
  - `AISHOP_EXEC_PROOT_LOADER` (اختیاری؛ وگرنه جست‌وجوی `proot-rs-loader` یا `libproot_rs_loader.so` کنار tracer)
  - `AISHOP_EXEC_PROOT_TMPDIR` (اختیاری؛ پیش‌فرض `<temp>/aishop-proot`)
  - `AISHOP_EXEC_RESOLV_CONF` (اختیاری؛ اگر فایل باشد به `/etc/resolv.conf` مهمان bind می‌شود)
  - `AISHOP_EXEC_PROOT_VERBOSE` (اختیاری، ۱ تا ۳ → `PROOT_VERBOSE`)
- `standard_binds(workspace_root, "/workspace")`: فضای کاری (در صورت تنظیم) + `/dev`، `/proc`، `/sys` اگر روی میزبان وجود داشته باشند. bindهای `/etc/resolv.conf` در صورت تنظیم اضافه می‌شوند. همهٔ bindها **خواندن/نوشتن** هستند چون PRoot گزینهٔ read-only ندارد.
- `ProotBackend::new` در زمان ساخت: tracer را canonicalize و بررسی فایل بودن؛ loader را پیدا/بررسی؛ ساخت پوشهٔ `tmp_dir`؛ اعتبارسنجی bindها (مسیر میزبان مطلق، UTF-8، بدون `:`؛ نرمال‌سازی مسیر مهمان مطلق). خطاها به `ExecError::Unavailable` تبدیل می‌شوند.
- `available()` در هر درخواست: حل RootFS از روی `AISHOP_EXEC_ROOTFS` (پوشهٔ مدیریت‌شده یا RootFS ساده)، بررسی پوشه بودن RootFS و وجود فایل‌های tracer/loader. یعنی نصب RootFS پس از ساخت مدیر هم باعث «آماده شدن» خودکار PRoot می‌شود.
- `build_invocation`:
  - argv: `-r <rootfs> --bind=<host>:<guest> ... -w <guest cwd> -- <command> <args...>` (بدون عبور از شل).
  - cwd مهمان: درخواست یا پیش‌فرض (`/workspace` اگر فضای کاری تنظیم شده باشد، وگرنه `/`)؛ باید مطلق و بدون `..` باشد.
  - محیط: محیط پیش‌فرض مهمان (مگر `clear_env`)، سپس `extra_env`، سپس `env` درخواست (کلید `PROOT_*` رد)، و در پایان `PROOT_LOADER` و `PROOT_TMP_DIR` اجباری. خود tracer با `env_clear()` اجرا می‌شود تا متغیرهای میزبان به مهمان سرریز نکنند.
  - cwd میزبان tracer: فضای کاری (اگر پوشه باشد) وگرنه `tmp_dir`، چون `Command` به پوشهٔ میزبان نیاز دارد و ترجمهٔ مسیر قبل از exec توسط خود tracer انجام می‌شود.
- `spawn` از همان plumbing مشترک استفاده می‌کند؛ پس timeout و kill گروه برای خود tracer اعمال می‌شود و فرزندان آن هم در همان گروه می‌مانند.

### ۶٫۳ بک‌اند `remote` (جای خالی)

- `RemoteBackend` با نام `remote` همیشه `available()` را خطا برمی‌گرداند: «remote execution is not implemented in this prototype…» (با ذکر endpoint اگر `AISHOP_EXEC_REMOTE_ENDPOINT` تنظیم شده باشد). `spawn` هرگز چیزی اجرا نمی‌کند.
- ثبت می‌شود تا مسیریابی، وضعیت بک‌اند و مقدار `remote` در درخواست از امروز قابل استفاده و آزمون باشد، و فردا فقط `RemoteBackend` عوض شود.

### ۶٫۴ انتخاب بک‌اند پیش‌فرض

- `ExecConfig::build`: دسکتاپ → بک‌اندهای `[native, proot?, remote]`؛ پیش‌فرض `auto` → `native`. اندروید → `[proot?, remote]`؛ پیش‌فرض `auto` → `proot` اگر تنظیم شده باشد، وگرنه `remote`.
- اگر `default_backend` نامی باشد که ثبت نشده (مثلاً `proot` بدون تنظیمات PRoot)، ساخت مدیر خطا می‌دهد.
- `AISHOP_EXEC_BACKEND` مقدار `native|proot|remote|auto` را تعیین می‌کند؛ مقدار ناشناخته → `UnknownBackend`.
- `AISHOP_EXEC_WORKSPACE` (در صورت تنظیم) بر ریشهٔ فضای کاری پاس‌داده‌شده اولویت دارد.

---

## ۷. استراتژی محدودیت‌ها، خروجی و خطاها

- **گروه فرایند:** فرزند با `process_group(0)` اجرا می‌شود؛ timeout → `kill(-pid, SIGKILL)` و سپس `wait` برای reap. پس از reap، PID روی `None` گذاشته می‌شود تا kill بعدی PID بازیافت‌شده را نکشد.
- **خواندن خروجی:** دو نخ جداگانه هر جریان را تا EOF می‌خوانند و فقط `max_output` بایت اول را نگه می‌دارند؛ اگر بایت بیشتری بیاید `truncated=true` می‌شود و بقیه دور ریخته می‌شود (فرایند پرگو نمی‌تواند لوله را پر کند و قفل شود). پس از reap حداکثر ۲ ثانیه (`STREAM_GRACE`) به خواننده‌ها مهلت داده می‌شود؛ اگر فرزندی از گروه فرار کرده و لوله را باز نگه داشته باشد، جریان خالی گزارش می‌شود تا فراخوانی هرگز معلق نماند.
- **شکست spawn:** `ExecError::Spawn{command, source}` با متن خطای سیستمی.
- **سیگنال:** اگر فرایند با سیگنال بمیرد `signal` پر می‌شود و `exit_code` تهی است؛ در پاسخ JSON میزبان `status` برابر `-1` می‌شود.
- **کد خروج غیرصفر** خطا نیست؛ `ExecResult` با `exit_code` برمی‌گردد.
- **حسابرسی:** `AuditEntry` شامل زمان پایان، بک‌اند، نام فرمان (نه محتوای آرگومان‌ها؛ فقط تعداد)، cwd، session، وضعیت (`ok` یا `error:<kind>`)، کد خروج، timeout و مدت است. ظرفیت پیش‌فرض ۲۵۶ رکورد حلقوی.

---

## ۸. سیم‌کشی میزبان و افزونه‌ها

### ۸٫۱ `plugin-sdk`

در trait `RuntimeServices` دو متد با پیاده‌سازی پیش‌فرض اضافه شد:

```rust
fn exec_request(&self, request: &[u8]) -> Result<Vec<u8>, PluginError>; // امن: بدون مدیر → خطا
fn exec_available(&self) -> bool { false }
```

ورودی/خروجی به‌صورت بایت JSON است تا trait برای مهمان WASM قابل استفاده بماند و نوعی از `exec-mgr` به SDK نشت نکند.

### ۸٫۲ `wasm-engine`

- `HostState` تغییر نکرد؛ در زمان `instantiate`، اگر `services.exec_available()` نباشد، `Capability::Process` از کپیِ capabilities حذف می‌شود. به این ترتیب `host_exec`، `host_spawn` و `host_require` همگی یکسان عمل می‌کنند: گواهی `process` عملاً وجود ندارد.
- شرط ویژهٔ `cfg!(target_os = "android")` از `granted()` حذف شد و جایش این قاعدهٔ عمومی نشست: «آنچه میزبان داده، همان معتبر است».
- `host_exec_impl`: ورودی JSON را می‌خواند، وجود `command` رشته‌ای را بررسی می‌کند (پیام‌های خطای قدیمی حفظ شده‌اند)، `Process` را بررسی می‌کند، سپس **کل بایت‌های درخواست** را به `services.exec_request(&bytes)` می‌دهد و پاسخ JSON مدیر را با `write_guest_result` به مهمان برمی‌گرداند. خطاهای `PluginError` با `fail_plugin_error` به‌صورت کد وضعیت/پیام در error slot منتقل می‌شوند.
- اگر میزبان مدیر نداشته باشد، خطای `PluginError::Host { operation: "exec", message: "no execution manager is wired into this host" }` (یا در سطح `BuiltinsServices`: «no execution manager is configured on this host») برمی‌گردد.
- `host_spawn` دست‌نخورده ماند: پس از تأیید کاربر همچنان با نبود اجراکننده خطا می‌دهد (رفتار قبلی حفظ شده).

### ۸٫۳ `crates/host`

- `BuiltinsServices` فیلد `executor: Option<Arc<ExecutionManager>>` گرفت، با متدهای `with_executor`، `with_executor_from_env(workspace_root)` و `executor()`.
- پیاده‌سازی `exec_available` = وجود مدیر و `has_available_backend()`.
- پیاده‌سازی `exec_request`: تجزیهٔ JSON به `ExecRequest`؛ `executor.execute`؛ ساخت پاسخ JSON با کلیدهای قدیمی `status`، `stdout`، `stderr` و کلیدهای تازه `exit_code`، `signal`، `timed_out`، `stdout_truncated`، `stderr_truncated`، `truncated`، `backend`، `duration_ms`، `session_id`. `stdout`/`stderr` مثل قبل رشتهٔ UTF-8 با جایگزینی بایت‌های نامعتبر اند (lossy).
- نگاشت خطاها: `InvalidRequest` و `UnknownBackend` → `PluginError::InvalidInput`؛ بقیه (`Unavailable`، `Denied`، `Busy`، `Spawn`، ...) → `PluginError::Host` با متن خطا.
- `list_services`: فقط اگر `cfg!(target_os = "android") && !self.exec_available()` باشد، نقش `shell` از کاتالوگ حذف می‌شود؛ در غیر این صورت نقش‌ها همان چیزی هستند که پل سرویس منتشر کرده است.
- `system_info` همچنان OS/arch واقعی را برمی‌گرداند (هیچ جعلی‌سازی «linux» انجام نشده).
- `crates/host/Cargo.toml`: افزودن وابستگی `exec-mgr`.
- `load_all_with_ui_and_workspace` اکنون به تابع جدید `load_all_with_ui_and_executor(..., executor: Option<Arc<ExecutionManager>>)` واگذار می‌کند: `None` → ساخت از `AISHOP_EXEC_*`، `Some` → مدیر صریح. `load_with_secrets_and_ui` هم `.with_executor_from_env(&workspace)` را صدا می‌زند. خطای پیکربندی فقط در لاگ ثبت می‌شود و مدیر نصب نمی‌شود (fail-closed).

### ۸٫۴ `plugins/tool-shell`

- `tools_list` دیگر به OS وابسته نیست و همیشه `shell.run` و `shell.tools.list` را برمی‌گرداند. استدلال: تصمیم «آیا این نقش در کاتالوگ باشد» متعلق به میزبان است؛ میزبان بدون مدیر اجرا، `process` را حذف و نقش `shell` را از کاتالوگ پنهان می‌کند، پس تبلیغ ابزار در افزونه وعدهٔ اشتباهی نمی‌دهد.
- تست `tools_list_is_empty_on_android` با `tools_list_is_platform_independent` جایگزین شد.
- خروجی wasm افزونه با `cargo build -p tool-shell --release --target wasm32-wasip1` دوباره ساخته شد (۳۸۷٬۸۵۵ بایت؛ خروجی در `plugins/tool-shell/target` است و در مخزن کامیت نمی‌شود؛ CI/بسته‌بندی باید آن را بسازد).
- `shell.run` هنوز فقط `command/args/cwd` را از `Context::exec` عبور می‌دهد؛ قابلیت‌های جدید مدیر (timeout، env، session، سقف خروجی، backend) از مسیر agent/plugin فعلاً در دسترس نیستند و در نقشهٔ راه آمده‌اند.

### ۸٫۵ `crates/host-android`

- تابع `build_android_executor(files_dir, workspace)` اضافه شد که مدیر PRoot را با این چیدمان می‌سازد:
  - RootFS: `<filesDir>/rootfs` (پوشه ساخته می‌شود؛ تا نصب RootFS معتبر، PRoot «در دسترس» نیست).
  - tmp: `<filesDir>/tmp/proot`.
  - sidecarها: ابتدا کنار `libhost_android.so` (از `/proc/self/maps`، فقط اگر کتابخانه از APK استخراج شده باشد)، سپس `<filesDir>/proot/`.
  - `ExecConfig` صریح با `default_backend = "proot"`، `workspace_root`، `standard_binds`.
- در `startServer`، اگر ساخت مدیر موفق باشد با `load_all_with_ui_and_executor` به روتر داده می‌شود؛ وگرنه `None` و خطا به stderr.
- **بدون تغییر Kotlin.** اما پیامدها:
  - کتابخانه‌های `libproot_rs.so` و `libproot_rs_loader.so` باید در APK (jniLibs/`arm64-v8a`) یا در `<filesDir>/proot/` قرار گیرند؛ در مخزن فعلی هیچ `.so` یا پوشهٔ `jniLibs` وجود ندارد.
  - اگر `android:extractNativeLibs="false"` باشد، `/proc/self/maps` مسیر `.apk!/lib/arm64-v8a/...` نشان می‌دهد و fallback `<filesDir>/proot/` لازم است؛ در غیر این صورت فایل کنار کتابخانه پیدا نمی‌شود.
- **این بخش روی هدف اندروید کامپایل نشده است.** تابع کمکی `build_android_executor` عمداً بیرون `cfg(target_os = "android")` نگه داشته شد تا روی میزبان type-check و تست شود (تست `android_executor_needs_sidecars_and_becomes_available_with_a_rootfs`). نقطهٔ فراخوانی JNI و `native_library_dir` فقط با بازبینی کد بررسی شده‌اند.

---

## ۹. تست‌ها و شواهد واقعی

### ۹٫۱ چه چیزی اجرا شد و نتیجه چه بود

| فرمان | نتیجه |
| --- | --- |
| `cargo test -p exec-mgr` | **۳۶ تست واحد موفق** + ۱ doctest موفق، ۰ شکست (چند بار پشت‌سرهم اجرا شد؛ زمان کل ≈۰٫۳۵ ثانیه). |
| `cargo test -p plugin-sdk` | ۲۶ تست + ۱ doctest موفق. |
| `cargo test -p wasm-engine` | ۱۷ تست موفق. |
| `cargo test -p host-android` | ۶ تست موفق (شامل تست جدید مدیر اندرویدی). |
| `cargo test -p tool-shell` | ۸ تست موفق. |
| `cargo clippy -p exec-mgr -p plugin-sdk -p wasm-engine -p host -p host-android -p tool-shell --all-targets -- -D warnings` | بدون خطا/هشدار (کد ۰). |
| `cargo check -p host --all-targets` | موفق. |
| `(cd plugins/tool-shell && cargo build -p tool-shell --release --target wasm32-wasip1)` | موفق؛ `tool_shell.wasm` = ۳۸۷٬۸۵۵ بایت. |
| `cargo build -p exec-mgr --example rootfs_install` + نصب Alpine واقعی | موفق؛ خروجی در بخش ۴٫۳. |
| `cargo test -p host` | **اجرا نشد.** تلاش برای اجرا با کرش/قطع محیط sandbox مواجه شد و طبق درخواست کاربر دستورات سنگین تکرار نشد. |

پوشش تست‌های `exec-mgr` (۳۶ مورد):

- `types`: پذیرش JSON با شکل قدیمی، محدودیت‌های نامعتبر/صفر/بیش‌ازحد، مقدار پیش‌فرض، قالب شناسهٔ نشست.
- `process`: نگه‌داشتن بایت‌های اول و پرچم برش در یک جریان.
- `native`: نگاشت `/workspace`، عبور مسیر بدون فضای کاری، رد `..`.
- `proot`: ساختار argv/env در tracer جعلی، نبود متغیرهای محیطی میزبان در مهمان، `clear_env`، cwd پیش‌فرض، اعتبارسنجی cwd/env (رد `PROOT_*`)، RootFS ناموجود → `Unavailable`، loader ناموجود در ساخت، timeout و kill گروه با tracer جعلی.
- `rootfs`: نصب از آرشیو، verify/activate/idempotency، رد checksum (بدون استخراج چیزی)، آرشیو با `..` خصمانه، آرشیو بدون shell (شکست سلامت)، نصب از URL با `Fetcher` جعلی و پاک‌شدن فایل موقت، اعتبارسنجی id، `resolve_rootfs` برای Managed/ساده/خطا.
- `manager`: اجرا و ثبت خروجی/کد خروج، cwd/env/نگاشت فضای کاری، عدم تفسیر آرگومان‌ها توسط شل، timeout و کشتن گروه، سقف خروجی و برش، سیاست فرمان مجاز و سقف‌ها، بک‌اند ناشناخته/remote ناموجود و وضعیت بک‌اندها، ساخت تنبل نشست و ادغام env، چرخهٔ start/status/kill/result/remove/audit، کشتن کارهای نشست با `close_session`، محدودیت هم‌زمانی، و مسیریابی به بک‌اند PRoot با tracer جعلی.

### ۹٫۲ آزمون PRoot تودرتو در این محیط (تأیید غایب)

این محیط خودش داخل یک runtime شبیه PRoot اجرا می‌شود (کرنل اندروید ۱۴ arm64، Debian trixie، `uid 10440`، بدون capability، `NoNewPrivs: 1`، `Seccomp: 2` با دو فیلتر، متغیرهای `PROOT_LOADER`/`PROOT_TMP_DIR` ارثی از لایهٔ بیرونی). تلاش برای اجرای `proot-rs` واقعی به‌صورت تودرتو:

- `PTRACE_SEIZE` → `EOPNOTSUPP` در این محیط؛ اما `PTRACE_TRACEME`، `PTRACE_SETOPTIONS`، `PTRACE_GETREGSET`، توقف‌های `PTRACE_SYSCALL` و `PTRACE_EVENT_EXEC` کار می‌کنند.
- با یک وصلهٔ آزمایشی محلی (غیرقابل تحویل؛ در `/tmp/opencode/proot-rs-traceme-fallback.patch` نگه داشته شده و بخشی از مخزن نیست): نصب فیلتر seccomp تودرتو موفق بود (`Seccomp_filters` از ۲ به ۳ رسید) و `SECCOMP_RET_ERRNO` کار کرد، اما رویدادهای `SECCOMP_RET_TRACE` هرگز به tracer داخلی نرسیدند (لایهٔ seccomp بیرونی آن‌ها را سرکوب می‌کرد).
- نتیجهٔ اجرا با وصله: برنامه چاپ `HELLO` داشت اما در واقع `dash` میزبان Debian را اجرا می‌کرد: `/etc/os-release` دبیان بود، `pwd` مسیر میزبان را نشان می‌داد، `id` برابر `10440` بود و `/bin/busybox` خطای `ENOENT` می‌داد؛ یعنی **هیچ ترجمهٔ مسیری رخ نداده بود**. با `PROOT_NO_SECCOMP=1` پس از یک ترجمه با کد ۱۳۲ (`SIGILL`) خارج شد.
- **جمع‌بندی:** اعتبارسنجی واقعی PRoot در این محیط **مسدود** است و وصلهٔ محلی قابل ارائه نیست. تست‌های PRoot فعلی فقط با tracer جعلی (`#!/bin/sh`) قرارداد argv/env/گروه فرایند را می‌سنجند و **اثبات‌کنندهٔ کارکرد ترجمهٔ مسیر PRoot نیستند**. اعتبارسنجی واقعی نیازمند دستگاه اندروید یا CI با هستهٔ مناسب است.

### ۹٫۳ آزمون Alpine واقعی

نصب آرشیو رسمی Alpine با `RootfsManager` (بخش ۴٫۳) با موفقیت انجام شد: تأیید sha256، استخراج ۵۲۰ ورودی، بررسی سلامت، فعال‌سازی `current`. این آزمون فقط مسیر مدیریت RootFS را پوشش می‌دهد.

---

## ۱۰. اندازه‌گیری‌ها

### ۱۰٫۱ اندازه‌گیری‌شده

| مورد | مقدار | توضیح |
| --- | --- | --- |
| tracer `proot-rs` (ساخت محلی، هدف میزبان) | ۵۹۴٬۷۳۶ بایت (≈۵۸۱ KiB) | PIE پویا aarch64 با مفسر گلایبک؛ **نه** ساخت اندروید |
| loader `proot-rs` | ۶۶٬۳۱۲ بایت (≈۶۵ KiB) | استاتیک، strip‌شده |
| منبع `proot-rs` | ۵۰ فایل `.rs`، ۱۲٬۹۱۷ خط | `src/` |
| آرشیو Alpine minirootfs 3.25.1 | ۴٬۰۴۸٬۱۳۱ بایت (۳٫۸۶ MiB) | sha256 مطابق بالادست |
| RootFS استخراج‌شدهٔ Alpine (حداقلی) | ۸٬۶۵۲٬۴۳۱ بایت مجموع فایل‌ها؛ ۸٬۶۵۷٬۳۸۶ بایت روی دیسک | ۵۲۰ ورودی tar، ۸۳ فایل، ۱۶ بسته |
| Alpine + bash/git/curl/wget (`alpine2`) | ۲۷٬۷۰۷٬۳۱۹ بایت (۲۶٫۴۲ MiB) | بدون `/proc`، `/dev`، `/sys`؛ پایگاه دادهٔ apk در آن آزمون ناسازگار بود |
| نسخهٔ ابزارها | BusyBox 1.38.0، apk-tools 3.0.12، bash 5.3.9، git 2.56.1، curl 8.24.0، wget 1.25.0 | اجرای ابزارهای اضافه از طریق loader musl |
| خروجی wasm افزونهٔ tool-shell | ۳۸۷٬۸۵۵ بایت | ساخت release با هدف `wasm32-wasip1` |
| زمان اجرای تست‌های `exec-mgr` | ≈۰٫۳۵ ثانیه برای ۳۶ تست | debug build |

### ۱۰٫۲ اندازه‌گیری‌نشده (باید در گام‌های بعدی سنجیده شود)

- زمان راه‌اندازی PRoot برای هر فرمان (روی دستگاه واقعی)، مصرف CPU/RAM/باتری، و هزینهٔ هم‌زمانی چند فرمان.
- اندازهٔ افزایشی APK پس از افزودن دو sidecar (و اینکه NDK چه اندازه‌ای تولید می‌کند؛ ساخت گلایبکی بالا نمایندهٔ اندازهٔ اندروید نیست).
- پایداری روی دستگاه واقعی، رفتار با SELinux/Seccomp دستگاه‌های مختلف، و مصرف حافظهٔ RootFS در حال اجرا.
- کارکرد `git clone/commit`، `curl`/`wget`، و `apk add` درون PRoot واقعی روی دستگاه.
- سرعت/زمان دانلود RootFS در اولین اجرا.

---

## ۱۱. تحلیل امنیتی

### ۱۱٫۱ PRoot مرز امنیتی نیست

خود پروژهٔ `proot-rs` صریحاً می‌گوید PRoot یک sandbox امنیتی نیست. این طراحی هم بر همان پایه است:

- ترجمهٔ مسیر و جعل uid صفر درون مهمان فقط «ظاهر» است؛ محدودیت‌های کرنل بر پایهٔ uid واقعی برنامه اعمال می‌شوند.
- مهمان به `/proc`، `/sys` و `/dev` میزبان (از طریق bind) دسترسی دارد. این می‌تواند اطلاعات فرایندها/سخت‌افزار میزبان را افشا کند و در `/dev` به گره‌های دستگاه (بسته به مجوزهای لینوکس و SELinux) دسترسی بدهد. **توصیه:** در نسخهٔ production به‌جای bind کل `/dev` فقط گره‌های لازم (`null`، `zero`، `urandom`، `tty`، `ptmx`، `fd`، `stdin/stdout/stderr`، در صورت نیاز `shm`) و `/proc` محدود bind شود؛ یا حداقل این تصمیم مستند و قابل‌پیکربندی باشد. در کد فعلی `standard_binds` کل `/dev`، `/proc`، `/sys` را bind می‌کند.
- **شبکه ایزوله نیست:** مهمان از پشتهٔ شبکهٔ میزبان/برنامه استفاده می‌کند و روی اندروید مجوز `INTERNET` برنامه را به ارث می‌برد. هیچ فیلتری روی مقصد شبکه‌ای وجود ندارد.
- از آنجا که PRoot یک tracer فضای کاربری است، خطا یا پوشش‌ندادن یک syscall توسط آن می‌تواند به دور زدن ترجمهٔ مسیر منجر شود؛ به همین دلیل نباید به‌عنوان تنها لایهٔ جداسازی به آن تکیه کرد. برای داده‌های حساس (کلیدهای API، پایگاه داده) باید جداسازی را در سطح سیستم‌عامل/رمزنگاری/مجوزها نگه داشت، نه PRoot.

### ۱۱٫۲ سیاست فایل‌ها و bindها

- فقط فضای کاری (`filesDir/workspace` روی `/workspace` یا ریشهٔ فضای کاری دسکتاپ) به‌صورت خواندن/نوشتن bind می‌شود. RootFS، پوشهٔ افزونه‌ها، UI، پایگاه داده و فایل‌های داخلی برنامه bind نمی‌شوند و درخت RootFS فقط از مسیر ترجمه‌شدهٔ خودش قابل دسترسی است.
- **قید:** PRoot گزینهٔ bind فقط‌خواندنی ندارد؛ فضای کاری درون مهمان قابل نوشتن است (که برای agent لازم است) و هر آسیبی به فضای کاری باید با نسخه‌پشتیبان/سیاست‌های میزبان مدیریت شود.
- اعتبارسنجی bind: مسیر میزبان باید مطلق، UTF-8 و بدون `:` باشد؛ مسیر مهمان باید مطلق و بدون `..` باشد و نسبت به `/` نرمال شود. bindهای تکراری در یک مسیر مهمان: آخری برنده است.
- `cwd` مهمان در PRoot باید مطلق و بدون `..` باشد. در بک‌اند native، نگاشت `/workspace` مسیرهای فرار با `..`/ریشه/prefix را رد می‌کند، اما سایر مسیرهای مطلق بدون بررسی عبور می‌کنند (فقط دسکتاپ؛ میزبان همان کاربر است).

### ۱۱٫۳ استخراج و نصب RootFS

- بدون تأیید sha256 (در صورت تعیین) هیچ چیز استخراج نمی‌شود؛ اسکن checksum جریانی است.
- محافظت در برابر traversal: رد `..`/root/prefix در مسیرها، رد هدف hardlink خارج از مقصد، استفاده از `unpack_in` با بررسی نتیجهٔ `Ok(false)` به‌عنوان خصمانه، سقف ۱ GiB و ۲۰۰٬۰۰۰ ورودی برای جلوگیری از بمب آرشیوی (فشرده‌سازی/گسترش).
- تست‌ها نشان می‌دهند آرشیو دارای `..`، checksum اشتباه، و RootFS ناقص (بدون shell) رد می‌شوند.
- **آنچه محافظت نمی‌شود:** سیم‌لینک‌های درون RootFS ممکن است به بیرون از درخت اشاره کنند (سیم‌لینک‌های واقعی RootFS هم همین‌طورند)؛ اگر آرشیو RootFS از منبع نامعتبر بیاید، مهاجم می‌تواند محتوای دلخواه در RootFS بگذارد. اعتماد به RootFS باید از طریق HTTPS + sha256 پین‌شده و در آینده امضای آرشیو تأمین شود. هیچ امضای دیجیتالی روی آرشیو بررسی نمی‌شود.
- فعال‌سازی `current` و نوشتن manifest اتمیک (فایل موقت + rename) است؛ در خطا نسخهٔ قبلی دست‌نخورده می‌ماند.

### ۱۱٫۴ محیط، متغیرها و شل

- درخواست‌های شل‌مانند عبور نمی‌کنند: آرگومان‌ها مستقیماً به `Command::new` (یا argv پروتکل PRoot) می‌روند؛ تست «عدم تفسیر آرگومان‌ها توسط شل» این را تأیید می‌کند. برای اجرای شل، فراخوان باید صریحاً `/bin/sh -c ...` درخواست کند.
- کلیدهای `PROOT_*` در `env` درخواست رد می‌شوند؛ tracer با محیط پاک اجرا و سپس فقط متغیرهای لازم (`PROOT_LOADER`, `PROOT_TMP_DIR`، در صورت تنظیم `PROOT_VERBOSE`) و محیط درخواست به آن داده می‌شود. بنابراین مهمان نمی‌تواند loader یا tmp را بازنویسی کند.
- `exec_available` نبودن مدیر روی اندروید باعث می‌شود `process` در زمان instantiate حذف شود؛ این شامل `host_require` هم می‌شود، پس افزونه‌ای که خواستار `process` باشد در همان ابتدا رد می‌شود.
- **حفرهٔ شناخته‌شدهٔ تأیید (approval):** در `crates/host/src/runtime.rs` تابع `service_tool_requires_approval` هیچ بازویی برای سرویس `shell` ندارد و manifest افزونهٔ `tool-shell` هم `write_tools` ندارد. بنابراین اگر Agent (با گواهی `service:*` یا `service:shell`) ابزار `shell.run` را از طریق پل سرویس صدا بزند، مسیر دو مرحله‌ای تأیید نوشتن در هسته دور زده می‌شود؛ یعنی `shell.run` در حالت‌های `readonly/full/ask` از مسیر `/call` ممکن است بدون تأیید اجرا شود. این وضعیت از قبل وجود داشت ولی با فعال‌شدن بک‌اند native در میزبان (پیش‌فرض دسکتاپ) و آیندهٔ PRoot روی اندروید مهم‌تر می‌شود. **توصیه: پیش از انتشار اندروید، یک سیاست تأیید/سطح دسترسی قابل‌پیکربندی برای shell اضافه شود و در حالت پیش‌فرض دستورهای شل از مسیر پل سرویس رد شوند؛** این کار در نقشهٔ راه آمده و عمداً بدون طراحی تأیید تعاملی انجام نشد تا shell عامل روی دسکتاپ نشکند.
- `host_exec` همچنان پاسخ را به‌صورت UTF-8 lossy برمی‌گرداند (کلیدهای `stdout`/`stderr` رشته‌ای)؛ خروجی دودویی از این مسیر قابل بازیابی نیست. مدیر خود بایت‌ها را نگه می‌دارد.

### ۱۱٫۵ منابع و کنترل‌ها

- محدودیت هم‌زمانی (پیش‌فرض ۸) از اجرای انبوه فرایندها جلوگیری می‌کند (`Busy`).
- timeout پیش‌فرض ۳۰ ثانیه، سقف ۱ ساعت، و kill گروه فرایند؛ **قید:** فرزندی که با `setsid()` از گروه جدا شود از `kill(-pid)` جان سالم به در می‌برد و می‌تواند یتیم بماند (اگرچه خواندن جریان با `STREAM_GRACE` قفل نمی‌شود). حبس کامل نیازمند cgroup/pid namespace است که در اندروید بدون root در دسترس نیست؛ باید در محدودیت‌ها مستند شود.
- سقف خروجی هر جریان از رشد حافظه جلوگیری می‌کند؛ داده‌های اضافه خوانده و دور ریخته می‌شوند تا لوله پر نشود.
- حسابرسی مقادیر env و متن آرگومان‌ها را ثبت نمی‌کند (فقط تعداد آرگومان‌ها) تا اسرار در لاگ نیفتد؛ اما نام فرمان، cwd و session ثبت می‌شود.
- `remote` هیچ داده‌ای ارسال نمی‌کند و همیشه در دسترس نیست؛ در آینده باید احراز هویت، TLS و سیاست جدا برای گره راه دور طراحی شود.

### ۱۱٫۶ تغییر سیاست اندروید

قبلاً `granted()` روی اندروید `Process` را همیشه رد می‌کرد. اکنون اگر مدیر PRoot با RootFS/tracer/loader آماده باشد، `exec_available()` درست است و `Process` بر اساس manifest پذیرفته می‌شود؛ این یک بازشدن عامدانهٔ قابلیت است و باید همراه با تأیید کاربر/حالت دسترسی در نسخهٔ نهایی کنترل شود. تا زمانی که RootFS نصب نشده یا sidecarها وجود ندارند، مسیر بسته می‌ماند.

---

## ۱۲. محدودیت‌های معماری فعلی (فهرست فشرده)

- `PRoot` واقعی نه تست عملکردی دارد و نه روی دستگاه دیده شده است؛ فقط قرارداد فرمان/محیط و plumbing با tracer جعلی آزموده شده است.
- `exec-mgr` فقط برای هدف میزبان ساخته/تست شده؛ bionic/اندروید نه.
- `host-android` روی اندروید کامپایل نشده است و هیچ sidecar یا jniLibs در مخزن نیست.
- RootFS به‌صورت خودکار در اولین اجرا دانلود نمی‌شود؛ UI/CLI نصب روی دستگاه وجود ندارد.
- API افزونه/عامل (`Context::exec` و `shell.run`) فقط `command/args/cwd` را منتقل می‌کند؛ timeout، env، session، سقف خروجی و انتخاب بک‌اند از مسیر افزونه در دسترس نیست.
- خروجی foreground فقط پس از پایان برمی‌گردد؛ PTY، streaming و لغو دستی (بیرون از timeout) وجود ندارد.
- `start` (پس‌زمینه) خروجی تدریجی نمی‌دهد و فقط پس از پایان `ExecResult` را در دسترس می‌گذارد.
- `close_session`/kill گروه نمی‌تواند فرزندان جدا‌شده با `setsid` را بکشد.
- `NodeManager` جداگانه‌ای وجود ندارد؛ فقط seam بک‌اند و مدیر فراهم است.
- `RemoteBackend` جای خالی است.
- `host_spawn` همچنان پیاده‌سازی نشده است.
- `host_exec` پاسخ UTF-8 lossy می‌دهد.
- تست‌های `host` (و هر تست end-to-end از طریق WASM/افزونه) در این محیط اجرا نشدند.
- سنجه‌های کارایی و مصرف حافظه روی دستگاه واقعی وجود ندارد.

---

## ۱۳. ارزیابی و جمع‌بندی

- آنچه به‌طور **تأییدشده** به دست آمد: یک crate مستقل و تست‌شده برای مدیریت اجرا با بک‌اندهای native/proot(آماده)/remote(جای خالی)، مدیریت RootFS با نصب واقعی Alpine و تأیید sha256، plumbing فرایند با timeout/سقف خروجی/گروه فرایند، هم‌زمانی/نشست/حسابرسی، و سیم‌کشی fail-closed به WASM Engine/میزبان/tool-shell. clippy سخت‌گیرانه و تست‌های شش crate سبز هستند.
- آنچه **تأیید نشده** و نباید به‌عنوان قابلیت آماده ارائه شود: اجرای واقعی PRoot (تودرتو در این محیط مسدود است)، بسته‌بندی و اجرای اندروید (NDK/jniLibs/Kotlin)، تست‌های crate `host`، دانلود RootFS در اولین اجرا، و همهٔ سنجه‌های کارایی/حافظه روی دستگاه.
- گام منطقی بعدی: باز کردن مسیر «روی دستگاه واقعی» با NDK build و smoke test، سپس سیم‌کشی نصب RootFS و سیاست تأیید shell.

---

## نقشهٔ راه گام‌به‌گام (کوچک و آزمون‌پذیر)

هر گام باید یک معیار پذیرش روشن و تست خودکار یا روش اجرای مشخص داشته باشد:

1. **بازسازی و تست‌های CI کامل:** `tool_shell.wasm` را در CI بسازید و `cargo test --workspace` (شامل `host`) را اجرا کنید. معیار: همهٔ تست‌ها سبز؛ افزودن تست E2E برای `host_exec` با بک‌اند native (echo، کد خروج، timeout، برش خروجی، رد بدون مدیر).
2. **تست‌های واحد میزبان برای سیم‌کشی جدید:** تست `BuiltinsServices::with_executor` + `exec_request` (نگاشت خطاها، کلیدهای JSON)، تست `list_services` روی اندروید با/بدون مدیر (در صورت امکان با `#[cfg]` یا تست منطق استخراج‌شده)، و تست حذف `Process` در `wasm-engine` هنگام `exec_available=false`. معیار: تست‌های جدید بدون نیاز به دستگاه سبز شوند.
3. **ساخت sidecar اندروید با NDK:** `proot-rs` را برای `aarch64-linux-android` بسازید (tracer پویا یا استاتیک، loader استاتیک) و در `jniLibs/arm64-v8a` با نام‌های `libproot_rs.so` و `libproot_rs_loader.so` قرار دهید؛ `extractNativeLibs` را بررسی/تنظیم کنید. معیار: `cargo check --target aarch64-linux-android -p host-android` و اجرای `--version`/smoke test روی دستگاه.
4. **Smoke test واقعی PRoot روی دستگاه:** RootFS حداقلی را در `<filesDir>/rootfs` نصب کنید (اول با adb) و درون اپ یک فرمان آزمایشی اجرا کنید: `cat /etc/os-release` (باید Alpine باشد)، `uname -m` (aarch64)، `id` (0 درون مهمان)، نوشتن/خواندن یک فایل در `/workspace`. معیار: خروجی درست Alpine و باقی‌ماندن اثر انگشت fake-root؛ ثبت زمان راه‌اندازی.
5. **نصب RootFS در اولین اجرا:** پیاده‌سازی `Fetcher` مبتنی بر HTTPS در میزبان (با استفاده از `ureq`/`rustls` موجود)، پین‌کردن sha256 و شناسه، فراخوانی `RootfsManager::install_from_url` در مسیر راه‌اندازی (یا دکمهٔ UI/CLI)، نمایش پیشرفت و خطا. معیار: تست محلی با `python3 -m http.server` + آرشیو Alpine؛ تست checksum اشتباه؛ راه‌اندازی مجدد بدون دانلود دوباره.
6. **تست کاتالوگ و اجرای عامل روی دستگاه:** پیش از نصب RootFS، `shell` در کاتالوگ نباشد و `shell.run` با خطای مجوز رد شود؛ پس از نصب، `shell.run` از مسیر Agent کار کند؛ timeout و سقف خروجی را از طریق agent نیز آزمایش کنید (پس از گام ۸). معیار: تست دستی/خودکار روی دستگاه.
7. **سیاست تأیید shell:** افزودن بازوی `shell` به `service_tool_requires_approval` یا طراحی حالت دسترسی/تأیید قابل‌پیکربندی (مثلاً `allow_shell_from_agent=false` پیش‌فرض) و تست‌های امنیتی. معیار: در حالت `readonly/ask` فراخوانی shell از پل سرویس رد شود مگر صراحتاً مجاز باشد.
8. **گسترش API افزونه و ABI:** افزودن پارامترهای اختیاری `timeout_ms`، `env`، `clear_env`، `max_output_bytes`، `session_id`، `backend` به `Context::exec`/`host_exec` و کلیدهای `exit_code`/`signal`/`timed_out`/`truncated` به `ExecResult` با حفظ سازگاری عقب‌رو؛ به‌روزرسانی schema ابزار `shell.run` و ساخت مجدد wasm. معیار: تست‌های WASM E2E روی هر دو نسخهٔ قدیم/جدید.
9. **تکمیل مدیر فرایند/نشست:** لغو دستی اجرای foreground، ثبت خروجی جریانی برای `start`، API/UI برای `list_processes`/`kill_process`/`audit_log`، و بررسی راهکار مهار فرزندان `setsid` (یا مستندسازی صریح). معیار: تست‌های چرخهٔ عمر و نشت فرایند.
10. **NodeManager و مسیر گره‌ها:** ساخت یک NodeManager نازک روی `ExecutionManager` (فهرست گره‌ها، انتخاب بر اساس `backend`/`session`، سیاست هر گره). معیار: تست مسیریابی بین دو مدیر محلی و یک گرهٔ جعلی.
11. **بک‌اند Remote Ubuntu:** طراحی پروتکل (احراز هویت، TLS، اجرا/لغو/خروجی)، پیاده‌سازی سرور آزمایشی و جایگزینی `RemoteBackend`. معیار: تست قرارداد با سرور جعلی و تست منفی نبود endpoint.
12. **پروفایل‌های RootFS و بهینه‌سازی اندازه:** آزمایش `apk add` درون PRoot واقعی، اندازه‌گیری، و تصمیم دربارهٔ لایهٔ از پیش آماده (مثلاً bash/git/curl) در برابر نصب به‌درخواست. معیار: جدول اندازه و زمان نصب تمیز روی دستگاه.
13. **انطباق مجوز و سخت‌سازی:** بستهٔ مجوز GPL (متن مجوز، منبع متناظر/Offer)، کاهش bindهای `/dev`/`/proc`/`/sys` به حداقل لازم یا پیکربندی‌پذیر کردن آن‌ها، و به‌روزرسانی مستندات کاربری دربارهٔ «PRoot sandbox نیست». معیار: بازبینی حقوقی + تست‌های رگرسیون bind/استخراج.

---

## منابع

- مخزن `proot-rs`: <https://github.com/localdesktop/proot-rs> (نسخهٔ ۰٫۲٫۰، کامیت `f94cf51`، مجوز GPL-3.0-or-later)
- استفادهٔ میزبان دسکتاپ از PRoot (مرجع الگو): `https://github.com/localdesktop` — نمونهٔ فراخوانی `libproot_rs.so` با `PROOT_LOADER`، `PROOT_TMP_DIR`، `-r`، `--bind` و `/usr/bin/env -i`
- آرشیو Alpine minirootfs 3.25.1 (aarch64): <https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/alpine-minirootfs-3.25.1-aarch64.tar.gz>
- فایل `latest-releases.yaml` آلپاین (برای تطبیق checksum): <https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/latest-releases.yaml>
- مستندات پروتکل WASM/Extism و کد موجود پروژه: `crates/plugin-sdk/src/wasm.rs`، `crates/wasm-engine/src/host.rs`، `crates/wasm-engine/src/engine.rs`
- مستندات امنیتی اندروید دربارهٔ `extractNativeLibs`/`nativeLibraryDir` (نیازمند بررسی در زمان بسته‌بندی؛ در این محیط در دسترس نبود)

