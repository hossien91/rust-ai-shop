# Rust AI Shop

بازنویسی هستهٔ اپلیکیشن «مدیر فروشگاه هوش مصنوعی» در Rust. اپ مرجع
`leverpol9797/ai-shop-manager` است (اندروید، Kotlin/Compose، ۸ ماژول Gradle) و
این مخزن فقط بازنویسی آن است.

ایدهٔ اصلی: **هسته فقط یک رجیستری است.** ایجنت، کلاینت مدل، ابزارها، ووکامرس،
MCP، درگاه‌ها، zenproxy و aether همه پلاگین‌اند؛ می‌توان آن‌ها را بدون بیلد مجدد
اپ نصب، حذف، آپدیت یا عیب‌یابی کرد.

> طراحی کامل در [ROADMAP-fa.md](ROADMAP-fa.md) آمده است (فارسی).
> معماری دقیق‌تر و قواعد داخلی در [docs/ARCHITECTURE-fa.md](docs/ARCHITECTURE-fa.md)
> توضیح داده شده است.
> پوستهٔ اندروید در [apps/android-kotlin/README-fa.md](apps/android-kotlin/README-fa.md).

## اصل حاکم: هسته فقط رجیستری است

`kernel` هیچ منطق دامنه‌ای ندارد: نه ایجنت، نه کلاینت مدل، نه ابزار، نه فروشگاه،
نه شبکه، نه ذخیره‌سازی و نه async runtime. فقط چهار مسئولیت دارد:

1. **رجیستری سرویس‌ها** — ثبت و یافتن سرویس با نام و نسخه (`provide` / `require`).
2. **رجیستری پلاگین‌ها** — مانیفست، شناسه، نسخه، وابستگی‌ها و چرخهٔ عمر.
3. **اعطای capability** — هر پلاگین فقط چیزهایی را می‌گیرد که در مانیفست خواسته است.
4. **رویدادها** — `loaded` / `started` / `stopped` / `failed` برای لاگ و عیب‌یابی.

هر کدی که به I/O، شبکه، مدل، ابزار یا UI نیاز دارد، جای آن **پلاگین** است، نه
`kernel`. این قاعده در مستند خود crate هم آمده است: `kernel` رجیستری است و بس.

## ساختار crateها

```text
rust-ai-shop/
├── Cargo.toml               workspace (resolver 3، edition 2024)
├── rust-toolchain.toml      کانال stable + rustfmt + clippy
├── ROADMAP-fa.md            نقشه راه کامل
├── README-fa.md             همین فایل
├── docs/
│   └── ARCHITECTURE-fa.md   معماری تفصیلی
├── crates/
│   ├── kernel/              رجیستری خالص؛ بدون I/O و بدون وابستگی داخلی
│   ├── plugin-sdk/          قرارداد پلاگین‌ها + ABI و trait `Secrets`
│   ├── config/              پیکربندی typed (config.toml) مستقل از host
│   ├── core/                مغز قابل‌آپدیت WASM: روتر HTTP، مدیر بسته، مجوز تأیید
│   ├── wasm-engine/         موتور wasmtime + ABI سازگار Extism + host functionها
│   ├── host/                بوت، کشف مانیفست، core/ui store، سرور HTTP، CLI
│   ├── host-android/        پل JNI برای اندروید (`libhost_android.so`)
│   ├── mcp-core/            کتابخانهٔ مشترک MCP
│   └── ...
├── plugins/
│   ├── agent/               حلقهٔ ایجنت: turn، registry ابزار، نشست
│   ├── model-openai/        کلاینت مدل OpenAI به‌صورت WASM
│   ├── hello-tool/          پلاگین نمونهٔ WASM (هدف wasm32-wasip1)
│   ├── storage-sqlite/      کتابخانهٔ SQLite موتور native
│   ├── store-woo/           پلاگین ووکامرس (WASM)
│   ├── ui/                  پلاگین ویرایش UI روی دیسک (`ui.apply/rollback`)
│   ├── tool-curl/، tool-fs/، tool-git/، tool-logs/، tool-shell/، tool-system/، mcp/، zenproxy/، ...
├── apps/
│   ├── android-kotlin/      پوستهٔ WebView (چهار فایل Kotlin + boot.html)
│   ├── android-probe/       پروب آزمایشی مسیر TLS اندروید
│   └── ...
├── ui/                      UI قابل‌ویرایش (Preact/htm) که روی دیسک نصب می‌شود
├── data/                    دادهٔ اجرا (host.log.jsonl، shop.db)
└── scripts/                 ابزارهای کاتالوگ/CI
```

`host` باینری `rust-ai-shop` را می‌سازد. `kernel` و `host` هر دو
`#![forbid(unsafe_code)]` دارند.

## Runtime پلاگین‌ها

- پلاگین‌ها **WASM** هستند و روی `wasmtime` در `crates/wasm-engine` با ABI سازگار
  Extism اجرا می‌شوند. glue میزبان در `crates/host/src/runtime.rs` است.
- host functionها (۱۵ مورد) شامل `log`، `kv`، `http` محدود، `secrets`، `fs` با
  scope، `storage`، `ui`، `clock`، `process` (روی دسکتاپ و اندروید، پشت تأیید) و
  `call_service` هستند.
- **پل سرویس** (`host_call_service`): پلاگین‌ها با capability `service:<name>` به
  provider نصب‌شده می‌رسند، نه به شناسهٔ پلاگین. `model-openai` سرویس
  `model = 1.0.0` را می‌دهد و `agent` از همین مسیر به مدل می‌رسد.
- **sidecar**: `crates/host/src/sidecar.rs` و دستور `sidecar run` فقط برای
  دسکتاپ/سرور/آزمایش باقی مانده‌اند. مسیر router/سرور و اندروید فقط WASM بارگذاری
  می‌کند و پلاگین دارای `[sidecar]` را رد می‌کند (`wasm_only`).
- **`plugin.invoke`** یک ابزار عیب‌یابی/تست **فقط‌خواندنی** است: می‌تواند ابزار
  غیرنوشتنی یا route غیرمدیریتی را با پارامترهای typed اجرا کند؛ نوشتن‌ها و
  routeهایی که به ابزار مدیریتی/نوشتنی برسند رد می‌شوند.
- **`logs.read` / `GET /logs`**: پلاگین `tool-logs` لاگ `host.log.jsonl` را
  می‌خواند و UI/ایجنت برای عیب‌یابی از آن استفاده می‌کنند.

## امنیت و تأیید (فاز ۱۹)

- **تأیید دومرحله‌ای:** برای نوشتن‌های حساس، اولین درخواست `requires_approval` با
  توکن برمی‌گرداند و هیچ کاری اجرا نمی‌شود؛ درخواست دوم با همان input و
  `approval` اجرا می‌شود. توکن ۶۰۰ ثانیه اعتبار دارد، یک‌بارمصرف است و به «نام
  ابزار + بایت‌های دقیق آرگومان‌ها» bind می‌شود. حالت‌های دسترسی `ask` (پیش‌فرض)،
  `readonly` و `full` هستند.
- **نوشتن‌های حساس گیت‌شده:** `storage.put`/`storage.delete`، `ui.apply`,
  `ui.rollback`، همهٔ `plugin.install/uninstall/enable/disable/reload/rollback`،
  `package.core.install`/`package.ui.install`/`package.plugin.install`،
  `package.core.rollback`/`package.ui.rollback`/`package.plugin.rollback` و
  `package.channel`/`package.catalog`، `shell.run`، `http.download`،
  `git.init`/`clone`/`add`/`commit`/`branch.create`/`branch.delete`/
  `branch.switch`/`fetch`/`pull`/`push` و نوشتن/ویرایش/ساخت/جابه‌جایی/کپی/حذف/
  export/import فایل‌های `fs.*` هستند.
  خواندن‌ها (از جمله `logs.read`، `plugin.list`، `ui.read`، `http.request`،
  `http.get`، `http.post`، `git.status`، `git.diff`، `git.log`، `git.show`،
  `git.branch.list`، `git.remote.list`، `plugin.invoke` فقط‌خواندنی) آزادند.
- **پل سرویس fail-closed است:** `tool_call` ایجنت نمی‌تواند از طریق
  `host_call_service` نوشتن حساس انجام دهد یا پلاگین/بسته نصب/حذف/فعال/غیرفعال/
  reload/rollback کند؛ چنین فراخوانی‌هایی `ApprovalDenied` می‌دهند. این عملیات
  شامل `shell.run`، `http.download` و ابزارهای نوشتنی `tool-git` هم می‌شوند و
  فقط از HTTP (`POST /call` با توکن top-level، `/plugins/*`، `/packages/*`) با
  تأیید کاربر در UI/کلاینت انجام می‌شوند. یعنی ایجنت داخل `tool_call` نمی‌تواند
  خودش `ui.apply/rollback`، `shell.run` یا نصب پلاگین را انجام دهد.
- **بازگشت خودکار:** core در دو slot (`current`/`previous`) با health probe
  `GET /live` بوت می‌شود؛ اگر core جدید جواب ندهد به previous برمی‌گردد و در
  `failed/` ثبت می‌شود. UI نیز اگر ظرف ۵ ثانیه `uiReady` را صدا نزند، پوسته
  `previous` را بازمی‌گرداند. نصب پلاگین خراب با وضعیت `failed` گزارش می‌شود و
  از history قابل rollback/حذف است.
- **مرزهای ثابت:** خود باینری موتور native/APK و مقادیر خام رازها قابل‌ویرایش
  توسط ایجنت نیستند؛ رازها فقط از Keystore/`Secrets` خوانده می‌شوند.
- **`ui.screenshot`** هنوز پیاده‌سازی نشده است (اختیاری/به تعویق افتاده).

## مدیریت فایل و صفحهٔ «فایل‌ها» (فاز ۲۰)

- **workspace محدود:** پلاگین WASM `tool-fs` همهٔ عملیات فایل را از طریق host
  function `fs` و `workspace` انجام می‌دهد: `fs.list`، `fs.read`، `fs.content`،
  `fs.stat`، `fs.write`، `fs.edit`، `fs.search`، `fs.mkdir`، `fs.move`،
  `fs.copy`، `fs.delete`، `fs.export` و `fs.import`. مسیرهای نسبی هستند و `..`، مسیر
  مطلق، بک‌اسلش، NUL و فرار از طریق symlink رد می‌شوند؛ نوشتن اتمیک است و خواندن
  آزاد، اما تغییرات نیازمند grant `fs:workspace` هستند. روی دسکتاپ/سرور ریشه
  کنار `data` است و روی اندروید `filesDir/workspace` است.
- **routeهای `/files/*`:** `GET /files`، `GET /files/content`، `PUT
  /files/content`، `POST /files/upload`، `POST /files/mkdir|move|copy|import`،
  `DELETE /files` و `POST /files/export` از مانیفست پلاگین روی شاهراه سرو
  می‌شوند. ابزارهای تغییردهنده در `write_tools` هستند و در حالت `ask` توکن
  تأیید می‌خواهند؛ موفقیت/خطای هر تغییر در `host.log.jsonl` ثبت می‌شود.
- **صفحهٔ «فایل‌ها» در UI:** مرور پوشه‌ها، پیش‌نمایش/ویرایش متن، ساخت/حذف/انتقال/
  کپی، آپلود و دانلود، جست‌وجو، دریافت از URL و دکمهٔ «ذخیره در Downloads»؛ این
  صفحه فقط `fetch("/files/*")` را صدا می‌زند و هیچ کد Kotlin ندارد.
- **export اندروید:** `fs.export` از طریق پل JNI به
  `AndroidBridge.exportToDownloads(name, mime, bytes)` می‌رسد. در API 29+ با
  `MediaStore.Downloads` و `RELATIVE_PATH=Download/rustaishop/` بدون مجوز حافظه
  می‌نویسد؛ در API 28 و پایین‌تر با `WRITE_EXTERNAL_STORAGE`
  (`maxSdkVersion="28"`) در `Environment.DIRECTORY_DOWNLOADS/rustaishop/`؛
  `MANAGE_EXTERNAL_STORAGE` استفاده نمی‌شود. نام فایل در هر دو سمت sanitize
  می‌شود و پیام خطای Kotlin به UI/لاگ برمی‌گردد. SAF برای انتخاب پوشهٔ دلخواه
  هنوز پیاده نشده است (اختیاری در نقشهٔ راه).
- **import:** `fs.import` فقط HTTPS را می‌پذیرد و میزبان باید در allowlist باشد
  (پیش‌فرض: `github.com` و میزبان‌های release/raw گیت‌هاب؛ افزودن با
  `AISHOP_FS_IMPORT_HOSTS` یا `Workspace::set_import_hosts`). فایل واردشده در
  workspace نوشته می‌شود و سپس می‌تواند export شود.

## اجرای فرمان و HTTP (PATH C)

- **اجرای native روی اندروید:** `crates/exec-mgr` فقط یک بک‌اند `native` دارد
  که با `std::process::Command` روی میزبان/برنامه اجرا می‌کند. روی اندروید این
  فرمان‌ها در UID و دامنهٔ SELinux خود برنامه و با ابزارهای toybox سیستم اجرا
  می‌شوند؛ PRoot، rootfs، sidecar یا شبیه‌سازی کاربر root وجود ندارد. محدودیت
  زمان، سقف خروجی، کشتن گروه فرایند، سقف هم‌زمانی، سیاست فرمان مجاز و لاگ
  حسابرسی همچنان در `exec-mgr` اعمال می‌شوند. `tool-shell` همان قرارداد
  `process` را دارد و `shell.run` اکنون از `write_tools` و گیت تأیید عبور می‌کند.
- **`tool-curl`:** پلاگین WASM جدید با نقش `http = 1.0.0` و capabilityهای
  `log`، `http:*` و `fs:workspace`. ابزارهای `http.request`، `http.get`،
  `http.post`، `http.download` و `http.tools.list` همه از host function
  `host_http` استفاده می‌کنند (نه سوکت مستقیم یا فرایند). پاسخ به‌صورت JSON با
  `status`، `headers` و بدنهٔ متنی (`body`) یا باینری (`body_base64`) برمی‌گردد؛
  سقف بدنهٔ پاسخ در میزبان ۸ MiB است. `http.download` فقط پاسخ 2xx را می‌نویسد،
  مسیر نسبی workspace را از طریق host function `fs` با `content_b64` ذخیره
  می‌کند و در `write_tools` قرار دارد (تأیید لازم است).
- **`tool-git`:** پلاگین WASM با نقش `git = 1.0.0` و capabilityهای `log`،
  `process` و `fs:workspace`. عملیات محلی مخزن (`git.init`، `git.status`،
  `git.diff`، `git.log`، `git.show`، `git.branch.list`، `git.remote.list`،
  `git.add`، `git.commit`، `git.branch.create/delete/switch`) به‌صورت
  درون‌پردازشی با کتابخانهٔ خالص `gix` (پین‌شده به `=0.87.1`) روی فایل‌سیستم
  workspace انجام می‌شوند و به باینری `git` نیاز ندارند؛ بنابراین روی اندروید
  هم بدون git قابل استفاده‌اند. فقط `git.clone`، `git.fetch`، `git.pull` و
  `git.push` از مسیر `Context::exec`/`host_exec` با آرگومان‌های جداگانه (بدون
  shell) در ریشهٔ workspace استفاده می‌کنند و به باینری `git` میزبان نیاز
  دارند. پیش از هر دستور به‌جز `git.init` و `git.clone`، وجود `.git` در خود
  workspace بررسی می‌شود تا مخزن خارجی/والد دست‌نخورده بماند. ابزارهای خواندنی
  `git.status`، `git.diff`، `git.log`، `git.show`، `git.branch.list`،
  `git.remote.list` و `git.tools.list` آزادند؛ `git.init`، `git.clone`،
  `git.add`، `git.commit`، `git.branch.create/delete/switch`، `git.fetch`،
  `git.pull` و `git.push` در `write_tools` هستند و از پل سرویس `ApprovalDenied`
  می‌گیرند. مسیرها، نام branch/remote، revision، پیام commit و URL کلون
  اعتبارسنجی می‌شوند (مسیر مطلق/`..`/pathspec magic، گزینه‌های `-`دار،
  `file://`، مسیر محلی و remote-helper مثل `ext::` رد می‌شوند). برای مسیرهای
  شبکه‌ای محیط git با `GIT_TERMINAL_PROMPT=0` و pager/editor غیرتعاملی اجرا
  می‌شود؛ تایم‌اوت دستورهای محلی ۲ دقیقه و شبکه‌ای ۱۰ دقیقه و سقف هر جریان
  خروجی ۲۵۶ KiB است. محدودیت‌های مسیر gix: هوک‌ها/filterها اجرا نمی‌شوند،
  `checkout` ساده است (submodule پشتیبانی نمی‌شود) و `git.diff` یک diff خطی
  ساده است؛ merge/rebase پوشش داده نمی‌شود. برای مقایسه، `git.status` و
  `git.commit` و `git.branch.*` مسیرهای gix هستند و تنها clone/fetch/pull/push
  به CLI وابسته‌اند.
- **`tool-fs` بدون تغییر:** عملیات فایل همچنان از `workspace` محدود و از طریق
  host function `fs` انجام می‌شود؛ این تغییر به آن دست نزده است.

## UI قابل‌ویرایش روی دیسک

- **چیدمان جدید UI:** هدر یک‌ردیفه با منوی همبرگری در راست (ارائه‌دهندگان،
  پلاگین‌ها، اسکیل‌ها، لاگ‌ها و تنظیمات)، سه تب «چت/فروشگاه/دستیار» در میانه و دکمهٔ
  سه‌نقطه در چپ برای کشوی ابزارها. کشوی چپ شامل «نشست‌ها» (ساخت، تغییر نام و
  حذف نشست) و «مدیریت فایل» است؛ صفحهٔ فایل‌ها به پلاگین `tool-fs` نیاز دارد.
  بسته‌ها و به‌روزرسانی‌ها از بخش تنظیمات در دسترس‌اند.
- **لاگ‌ها:** صفحهٔ «لاگ‌ها» در منوی همبرگری آخرین رخدادهای
  `host.log.jsonl` را از مسیر `GET /logs?limit=N` می‌خواند (نیازمند پلاگین
  فعال `tool-logs`). فهرست تازه‌ترین را بالای صفحه نشان می‌دهد، سطح هر رخداد
  را با برچسب «اطلاع/هشدار/خطا» مشخص می‌کند، دکمهٔ «به‌روزرسانی» و انتخاب
  ۵۰ تا ۵۰۰ مورد آخر را دارد و برای هر ردیف و کل فهرست دکمهٔ کپی گذاشته شده
  است.
- **چت و دستیار:** اسکیل‌های جداگانه (بر اساس بخش) به‌صورت پیام سیستمی به مدل
  تزریق می‌شوند و نشست‌ها و اسکیل‌ها در `localStorage` مرورگر/WebView ذخیره
  می‌شوند. وقتی پلاگین `agent` نصب، فعال و بارگذاری‌شده باشد، ارسال پیام از هر
  دو تب یک نوبت واقعی ایجنت را از طریق `POST /call` با `agent.run` اجرا می‌کند:
  مدل فهرست زندهٔ ابزارها را می‌بیند، `tool_call`ها در هاست اجرا می‌شوند و
  پاسخ نهایی همراه با نام ابزارهای اجراشده در حباب پاسخ نشان داده می‌شود.
  تاریخچهٔ قابل‌مشاهدهٔ نشست هم در فیلد `history` به `agent.run` فرستاده
  می‌شود تا مدل پیام‌های بالاتر را ببیند، حتی اگر نشست `kv` ایجنت خالی باشد یا
  پیام‌های قبلی در حالت چت ساده ثبت شده باشند. اگر
  `agent` در دسترس نباشد، رفتار قبلی برقرار است و پیام‌ها به
  `/v1/chat/completions` می‌روند. مدل انتخابی کمپوزر به‌عنوان فیلد `model` در
  `agent.run` فرستاده می‌شود و ایجنت آن را در هر دور به `model.chat` می‌رساند.
- **Auto-compact چت و دستیار:** پیش از هر ارسال، مصرف تقریبی نشست با پنجرهٔ
  context همان مدل سنجیده می‌شود (از `context_window` پاسخ `/v1/models` یا
  پروفایل ارائه‌دهنده؛ فقط برای مدل‌های ناشناخته پیش‌فرض ۱۲۸٬۰۰۰ توکن). وقتی
  فضای آزاد از ۱۰٪ پنجره یا ۳۲٬۷۶۸
  توکن کمتر شود، تاریخچهٔ پاسخ‌داده‌شده با یک درخواست اضافه به همان مدل خلاصه
  و به‌صورت یک checkpoint (با `<compacted-summary>` و در صورت وجود
  `<recent-messages>`) جایگزین می‌شود؛ پیام جدید کاربر دست‌نخورده می‌ماند. این
  checkpoint در همان نشست `localStorage` ذخیره می‌شود و در چت به‌صورت کارت
  «خلاصهٔ خودکار گفتگو» با تعداد پیام‌های فشرده‌شده و متن کامل بازشدنی نمایش
  داده می‌شود. اگر مدل با خطای پرشدن context پاسخ دهد، UI یک بار compaction
  اجباری انجام می‌دهد و همان درخواست را تکرار می‌کند؛ شکست خلاصه‌سازی مانع
  ارسال عادی پیام نیست. پنجرهٔ کوچک‌تر از ۶۵٬۵۳۶ توکن به‌جای ۳۲٬۷۶۸ توکن
  headroom نسبی (۲۵٪) می‌گیرد تا هر درخواست باعث compaction نشود.
- **پنجرهٔ context هر مدل:** پنجرهٔ واقعی مدل‌های رایگان Zen از متادیتای
  ارائه‌دهندهٔ `opencode` در `models.dev` (`limit.context`) در پلاگین
  `zenproxy` ثابت شده است (مثلاً `big-pickle` و
  `deepseek-v4.1-flash-free` برابر ۲۰۰٬۰۰۰، `iceman-free` برابر ۲۶۲٬۱۴۴ و
  `hy4-flash-free` برابر ۱٬۰۴۸٬۵۷۶ توکن) و کاتالوگ زنده اگر فیلد
  `context`/`limit.context` داشته باشد آن را جایگزین می‌کند. خروجی
  `proxy.models` و `proxy.catalog` فیلد `context_windows` را برمی‌گرداند و
  هسته آن را در `/v1/models` به‌صورت `context_window` هر مدل به UI می‌رساند.
  UI پنجرهٔ هر مدل را کنار نامش در فهرست انتخاب مدل، مدل پیش‌فرض تنظیمات و
  فهرست مدل‌های Zen نشان می‌دهد و auto-compact هر مدل را با پنجرهٔ خودش
  می‌سنجد. خود مدل هم بی‌اطلاع نمی‌ماند: چت ساده پنجره، مصرف تقریبی و
  باقی‌مانده را در system prompt می‌بیند و `agent.run` با فیلد
  `context_window` در هر دور بودجهٔ زندهٔ همان دور را به system prompt اضافه
  می‌کند تا پاسخ و انتخاب ابزارش را متناسب با ظرفیت مدل تنظیم کند.
- **ارائه‌دهندگان:** صفحهٔ «ارائه‌دهندگان» پروفایل‌های API سازگار با OpenAI را
  به‌صورت عمودی نشان می‌دهد؛ کارت «Zen proxy» همیشه اول و ثابت است و مستقیم
  (بدون رله) کار می‌کند. هر پروفایل نام، Base URL، یک یا چند کلید API (چرخشی
  بین کلیدها و جایگزینی خودکار در خطای ۴۰۱/۴۰۲/۴۰۳/۴۲۹)، مدل‌های منتخب
  (دکمهٔ «بارگذاری مدل‌ها» و پنجرهٔ انتخاب با «انتخاب همه/لغو انتخاب همه») و
  کلید رلهٔ اختصاصی دارد. آدرس رله در پایین همین صفحه به‌صورت سراسری ذخیره
  می‌شود و درخواست‌های رله‌شده سربرگ‌های `x-relay-target` و `x-relay-path` را
  همراه دارند. مدل‌های همهٔ پروفایل‌ها در `/v1/models` ادغام می‌شوند و
  `/v1/chat/completions` هر مدل را به پلاگین مالک آن می‌فرستد. نصب تازهٔ
  `model-openai` هیچ پروفایل آماده‌ای نمی‌سازد؛ فقط تنظیمات قدیمیِ تک‌پروفایلی
  (در صورت وجود) به پروفایل `default` منتقل می‌شوند. هر پروفایل فیلد اختیاری
  «پنجرهٔ context (توکن)» دارد؛ خالی گذاشتن آن (یا فرستادن `context_window: 0`)
  مقدار ذخیره‌شده را پاک می‌کند و UI به پیش‌فرض ۱۲۸٬۰۰۰ برمی‌گردد.
- **MCP:** بخش «MCP» در منوی همبرگری فهرست سرورهای MCP را نشان می‌دهد؛
  دکمهٔ «افزودن MCP» پنجره‌ای برای نام، آدرس، سربرگ‌های اختیاری
  `Authorization` و `Cookie` (در Keystore) و فعال بودن باز می‌کند. هر سرور
  کارت جداگانه با تنظیمات، اتصال/قطع اتصال، فعال/غیرفعال کردن و حذف دارد و
  ابزارهای سرور متصل را نشان می‌دهد. پلاگین `mcp` برای دسترسی به هر سروری که
  کاربر وارد کند مجوز `http:*` دارد.
- **مدل‌های Zen proxy:** در صفحهٔ تنظیمات پلاگین «Zen proxy» (کنار فیلد کلید
  API) بخش «مدل‌های صفحهٔ چت» قرار دارد. دکمهٔ «بارگذاری مدل‌ها» کاتالوگ کامل
  رایگان Zen (زنده یا فهرست داخلی پلاگین) را با کادر انتخاب می‌آورد؛ فقط
  مدل‌های تیک‌خورده در فهرست انتخاب مدل صفحهٔ چت دیده می‌شوند. مدل دلخواهی که
  در کاتالوگ نیست (مثل `subq-savant-1.4-free`) هم از همان بخش اضافه می‌شود.
   انتخاب و مدل‌های سفارشی در KV پلاگین ذخیره می‌شوند و پس از ذخیره،
  `/v1/models` بلافاصله به‌روزرسانی می‌شود. اگر مدلی از سوی OpenCode منسوخ
  شود (پاسخ 410 `ModelDeprecated`)، خطای خود OpenCode نمایش داده می‌شود و
  پلاگین بی‌صدا به مدل دیگری سوییچ نمی‌کند. خطاهای موقت (۴۲۹/۵xx/قطعی
  انتقال) روی همان مدل یک بار با backoff تکرار می‌شوند، سپس همهٔ مدل‌های رایگان
  امتحان می‌شوند و سلامت/سردی مدل‌ها در KV می‌ماند تا درخواست بعدی مدل سالم را
  جلو بیندازد. پنجرهٔ context هر مدل از کاتالوگ/متادیتای داخلی کنار نامش
  نمایش داده می‌شود.
- **کمپوزر چت/دستیار:** دو ردیف؛ ردیف اول ورودی متن و دکمهٔ ارسال/توقف در چپ،
  ردیف دوم (از چپ به راست) پیوست فایل/عکس، سطح دسترسی، مصرف توکن و انتخاب
  مدل. هر چهار کنترل منوی بالارونده دارند. اینتر در کادر متن خط جدید می‌سازد
  و ارسال با دکمهٔ ارسال یا Ctrl+Enter انجام می‌شود. منوی مصرف توکن آمار کل
  همین نشست را از `usage` پاسخ‌ها نشان می‌دهد: مجموع توکن‌ها، نرخ کش (از
  `prompt_tokens_details.cached_tokens`)، ورودی بدون کش، ورودی کش‌شده و
  خروجی. زیر هر پیام نیز آیکون ریز کپی قرار دارد. این کمپوزر فقط در تب‌های
  چت و دستیار است و تب فروشگاه تغییری نکرده است.
- **پیوست‌ها:** فایل متنی (تا ۵۱۲ کیلوبایت، حداکثر ۸۰هزار کاراکتر) داخل متن
  پیام کاربر قرار می‌گیرد. عکس فقط در همان گفتگو پیش‌نمایش داده می‌شود و چون
  پلاگین مدل فعلی ورودی متنی می‌گیرد، محتوای تصویر برای مدل ارسال نمی‌شود؛ این
  موضوع در منوی پیوست به کاربر اعلام می‌شود.
- **فونت:** وزیرمتن (چهار وزن، نسخهٔ 33.003) به‌صورت self-hosted در
  `ui/vendor/vazirmatn/` قرار دارد و در `ui/style.css` تعریف شده است.
- فایل‌ها در `<filesDir>/ui/current/` سرو می‌شوند و ایجنت از طریق پلاگین `ui`
  (`ui.list/read/write/apply/rollback/status`) آن‌ها را می‌خواند/ویرایش می‌کند.
- `ui.write` فقط در `candidate/` می‌نویسد و آزاد است. `ui.apply` پس از تأیید،
  `index.html`/`app.js` را اعتبارسنجی و اتمیک جابه‌جا می‌کند، نسخه/reload را
  افزایش می‌دهد و UI را reload می‌کند. `ui.rollback` نیز با تأیید انجام می‌شود.
- routeهای `GET /ui/status`، `GET /ui/index.html` و `POST /ui/reload` برای
  مانیتور/تست در دسترس‌اند.

## بیلد، تست و اجرا

```bash
cargo build --workspace
cargo test --workspace
```

ابزار Rust از `rust-toolchain.toml` خوانده می‌شود: کانال `stable` همراه با
`rustfmt` و `clippy`. نسخهٔ Edition پروژه ۲۰۲۴ و `rust-version` آن ۱٫۸۵ است.

### اجرای host

```bash
cargo run -p host -- status
cargo run -p host -- events
cargo run -p host -- list
cargo run -p host -- installed
cargo run -p host -- enable ID
cargo run -p host -- disable ID
cargo run -p host -- install --from DIR | --archive FILE | --url URL [--overwrite] [--sha256 HEX]
cargo run -p host -- update --from DIR
cargo run -p host -- uninstall ID
cargo run -p host -- history
cargo run -p host -- rollback
cargo run -p host -- doctor
cargo run -p host -- kv get KEY | kv set KEY VALUE | kv del KEY
cargo run -p host -- call ID --tool NAME [--input JSON]
cargo run -p host -- sidecar run ID [--tool NAME] [--input JSON]
```

گزینه‌ها (پیش از دستور یا بعد از آن پذیرفته می‌شوند):

```text
--plugins DIR   پوشهٔ پلاگین‌ها، پیش‌فرض ./plugins
--data DIR      پوشهٔ داده، پیش‌فرض ./data
--config FILE   فایل پیکربندی (پیش‌فرض ./config.toml)
```

دستورها:

| دستور | کار |
|---|---|
| `status` | پلاگین‌های درون‌ساز را نصب می‌کند، مانیفست‌ها را کشف و پلاگین‌ها را در ترتیب وابستگی بالا می‌آورد، سپس وضعیت هر پلاگین و سرویس‌ها را چاپ می‌کند (دستور پیش‌فرض). |
| `events` | همان `status`، و در پایان رویدادهای چرخهٔ عمر را به‌صورت JSON line چاپ می‌کند. |
| `list` | فقط مانیفست‌های کشف‌شده را با شناسه، نسخه و مسیر پوشه چاپ می‌کند. |
| `installed` | فهرست پلاگین‌های نصب‌شده به‌صورت جدول (شناسه، نسخه، فعال). |
| `enable ID` | فعال‌کردن دوبارهٔ پلاگین غیرفعال (در بوت بعدی شروع می‌شود). |
| `disable ID` | غیرفعال‌کردن پلاگین بدون حذف آن. |
| `install ...` | نصب پلاگین از پوشه/آرشیو/URL با کنترل `sha256` اختیاری و `--overwrite`. |
| `update --from DIR` | نصب/آپدیت پلاگین از پوشه و حفظ وضعیت فعال/غیرفعال. |
| `uninstall ID` | حذف پلاگین و ثبت در history. |
| `history` | تاریخچهٔ عملیات پلاگین، جدیدترین اول. |
| `rollback` | برگرداندن آخرین عملیات‌های پلاگین (`--steps` اختیاری). |
| `doctor` | بررسی پلاگین‌های نصب‌شده و خروج با خطا در صورت مشکل. |
| `verify --plugin DIR [--trusted-keys FILE]` | بررسی مانیفست (`host_min` و امضای ed25519). |
| `kv get/set/del` | خواندن/نوشتن/حذف در فروشگاه native `shop.db`. |
| `sidecar run ID ...` | اجرای end-to-end یک پلاگین sidecar روی دسکتاپ/سرور: بررسی مانیفست امضاشده، spawn، health check، اجرای اختیاری یک ابزار و سپس توقف. |
| `call ID --tool NAME [--input JSON]` | اجرای یک ابزار پلاگین WASM. |

## پلاگین‌ها

هر پلاگین یک پوشه با فایل `plugin.toml` است (نمونه واقعی در `plugins/*`). پلاگین
`agent` با capabilityهای `log`، `kv` و `service:model` و نیازمندی به `storage` و
`model` کار می‌کند و پلاگین‌های `model-openai`/`zenproxy` سرویس `model` را ارائه
می‌دهند. ابزارهای نوشتنی پلاگین‌ها در `write_tools` مانیفست مشخص می‌شوند و از گیت
تأیید هسته عبور می‌کنند.

## اندروید

APK اندروید فقط یک پوستهٔ WebView است:

- `apps/android-kotlin` شامل چهار فایل Kotlin (`MainActivity`, `AndroidBridge`,
  `KeystoreBridge`, `NativeBackend`)، `assets/boot.html`، منابع XML و
  `libhost_android.so` + `libc++_shared.so` است. هیچ plugin/UI/core یا کد دامنه‌ای
  در APK نیست.
- WebView ابتدا `boot.html` را از `assets` باز می‌کند؛ `NativeBackend` سرور Rust
  را روی `http://127.0.0.1:8080` بالا می‌آورد و UI از `<filesDir>/ui/current`
  سرو می‌شود. توکن Bearer در Rust ساخته می‌شود و از `android.token()` به WebView
  می‌رسد.
- در نصب تازه، `boot.html` کاتالوگ v2 را می‌خواند و `core`/`ui`/پلاگین‌ها را در
  زمان اجرا نصب می‌کند. در نبود شبکه، پیام خطا و دکمهٔ تلاش مجدد نشان داده می‌شود.
- **تونل دیباگ:** با `adb forward tcp:18080 tcp:8080` می‌توان به سرور دستگاه از
  میزبان وصل شد. مسیرهای محافظت‌شده توکن Bearer می‌خواهند؛ برای تست محلی توکن را
  از `window.android.token()` بگیرید یا از یک تونل احراز هویت‌شده استفاده کنید و
  به این توکن مثل هر رمز دیگری اعتماد نکنید. برای گزینه‌های بیلد به
  [README پوستهٔ اندروید](apps/android-kotlin/README-fa.md) مراجعه کنید.
- **بازبینی APK در CI:** دو step «Audit the Android shell» و «Audit APK contents»
  فقط `assets/boot.html`، چهار فایل Kotlin و دو کتابخانهٔ native را می‌پذیرند و
  هر `.wasm/.zip/.toml` یا پوشهٔ `assets/plugins|ui|core` را رد می‌کنند.
- **اجرای shell روی اندروید:** `host-android` هنگام `startServer` یک مدیر
  `exec-mgr` با بک‌اند native می‌سازد و در صورت موفقیت به روتر می‌دهد. بنابراین
  `shell.run` روی اندروید در دسترس است، اما فقط در UID/SELinux خود برنامه و با
  ابزارهای toybox سیستم؛ این یک sandbox نیست و root یا توزیع لینوکسی (apt/apk)
  فراهم نمی‌کند. اگر ساخت مدیر شکست بخورد، `process` به‌صورت fail-closed
  برداشته می‌شود. `shell.run` از مسیر پل سرویس `ApprovalDenied` می‌دهد و از
  `/call` تأیید دومرحله‌ای می‌خواهد. ابزارهای خواندنی `tool-fs` از طریق
  `tool_call` کار می‌کنند، اما نوشتن (`fs.write`، `fs.edit`، `fs.delete` و ...)
  و `http.download` از داخل `tool_call` عمداً fail-closed رد می‌شود؛ نوشتن از
  مسیر UI/HTTP با تأیید هسته انجام می‌شود. **ساخت هدف اندروید با NDK/JNI و تست
  روی دستگاه در این محیط انجام نشده است.**

## تست‌ها و CI

- CI: `cargo fmt --check`، `cargo clippy --workspace --all-targets -- -D warnings`،
  بیلد پلاگین‌های WASM از جمله `ui`، سپس `cargo test --workspace`؛ پس از آن job
  ساخت APK با auditهای بالا.
- تست‌های end-to-end فاز ۱۹ در `crates/host/src/serve.rs`:
  - `agent_ui_edit_apply_reload_and_rollback_end_to_end` (ویرایش UI، apply، تأیید،
    reload و rollback) — فقط وقتی `ui.wasm` ساخته شده باشد اجرا می‌شود؛ در CI ساخته
    می‌شود و نبودش panic است.
  - `a_staged_broken_core_update_boots_the_previous_core` (آپدیت خراب core، بوت
    با core قبلی و ثبت rollback).
  - `broken_plugin_install_is_reported_failed_and_rolls_back_or_is_removed` (نصب
    پلاگین خراب، وضعیت `failed`، rollback/حذف).
- نصب تمیز با تست‌های bootstrap/core_store و smoke CI پوشش داده می‌شود؛ تست e2e
  جداگانه برای آن اضافه نشده است.
- تست‌های فاز ۲۰: تست‌های واحد `crates/host/src/workspace.rs` (عملیات فایل، رد
  `..`/symlink، sink خروجی، allowlist ورودی)، تست‌های پلاگین `tool-fs`، و
  `call_service_denies_storage_writes_and_allows_reads` در `runtime.rs` که
  نوشتن‌های `fs.*` را روی پل سرویس رد می‌کند. این تست‌ها و تست‌های دستگاه
  Android 29+/28 هنوز اجرا نشده‌اند؛ export فقط در سطح کد/بررسی ایستا پوشش دارد.
- تست‌های PATH C: `exec-mgr` (۲۱ تست + ۱ doctest)، `tool-curl` (۱۱ تست واحد و
  بیلد `wasm32-wasip1`)، `tool-git` (۱۲ تست واحد شامل round-trip واقعی با gix
  بدون نیاز به باینری git برای عملیات محلی، و بیلد `wasm32-wasip1`)،
  `tool-shell` (۸ تست)، `plugin-sdk` (۲۸ تست + ۱
  doctest)، `wasm-engine` (۱۷ تست)، `host-android` (۵ تست) و
  `cargo check -p host --all-targets` در این محیط اجرا شدند؛ کامپایل هدف
  اندروید و اجرای واقعی روی دستگاه انجام نشد.

## وضعیت فازها

| فاز | موضوع |
|---|---|
| ۰ | ✅ Scaffold: workspace، `kernel`، `host` |
| ۱ | ✅ تکمیل `kernel`: نسخه‌بندی، حل وابستگی، capability، رویدادها |
| ۲ | ✅ `host`: loader، مانیفست TOML، نصب از پوشه/URL، enable/disable، rollback، لاگ |
| ۳ | ✅ `runtime-wasm` (اکنون wasmtime با ABI سازگار Extism) + host functionها + پلاگین نمونه |
| ۴ | ✅ `runtime-native`: sidecar روی دسکتاپ/CLI (در مسیر سرور/اندروید رد می‌شود) |
| ۵ | ✅ `config` + `storage-sqlite` + trait `Secrets` (نهایتاً storage native در فاز ۱۸) |
| ۶ | ✅ `model-openai` + `agent` + پل سرویس + دستور `call` |
| ۷ | ✅ `tool-fs`، `tool-shell`، `tool-logs`، `tool-system` |
| ۸ | ✅/🔶 `mcp` (WASM؛ اتصال به سرور واقعی باقی‌مانده) |
| ۹ | ✅ `store-woo` واقعی: REST `wc/v3`، اعتبارنامه از secrets، تأیید نوشتن |
| ۱۰ | ✅ `zenproxy` (بازنویسی WASM؛ nodejs-mobile حذف شد) |
| ۱۱ | — (Aether به فاز ۲۱ منتقل شد) |
| ۱۲ | `gateway-telegram` |
| ۱۳ | `apps/server` |
| ۱۴ | ✅ UI روی دیسک (WebView + Preact/htm) + کاتالوگ v2 پایه |
| ۱۵ | ✅ ابزار ویرایش UI برای ایجنت + reload و برگشت خودکار UI |
| ۱۶ | ✅ core قابل‌آپدیت WASM + wasmtime + A/B و boot probe |
| ۱۷ | ✅ کاتالوگ v2 کامل، کانال‌های stable/dev و مدیر بسته |
| ۱۸ | ✅ storage در موتور native + جمع‌بندی sidecarها |
| ۱۹ | ✅ کد امنیت/عیب‌یابی/e2e/تحویل (تأیید نهایی با CI/دستگاه باقی‌مانده) |
| ۲۰ | ✅ پلاگین `tool-fs` کامل، workspace محدود، صفحهٔ «فایل‌ها» و export به Downloads (تأیید نهایی با CI/دستگاه باقی‌مانده) |

## چه چیزی هنوز نیست

- `ui.screenshot` (اختیاری/به تعویق افتاده)؛
- پلاگین `gateway-telegram` (فاز ۱۲)؛
- `apps/server` روی VPS اوبونتو (فاز ۱۳)؛
- باینری ثابت arm64 برای Aether (فاز ۲۱)؛
- اتصال واقعی MCP به یک سرور بیرونی (کد و تست‌های پلاگین موجودند).
- کامپایل و تست مسیر native اندروید (`host-android` + JNI) و `tool-curl` و
  `tool-git` روی دستگاه واقعی؛ در این محیط NDK/SDK/دستگاه اندروید موجود نبود.

## مجوز

Apache-2.0 (طبق فیلد `license` در `Cargo.toml`).
