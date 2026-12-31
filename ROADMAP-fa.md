# نقشه راه rust-ai-shop

**هدف:** یک هستهٔ Rust که فقط **رجیستری** است و همهٔ قابلیت‌ها (ایجنت، مدل، ابزارها، فروشگاه ووکامرس، MCP، درگاه‌ها، zenproxy، aether) به‌صورت پلاگین روی آن سوار می‌شوند؛ نصب/حذف/آپدیت/عیب‌یابی بدون بیلد مجدد اپ. در **نسل ۲** حتی مغز (`core`)، رابط کاربری (`ui`) و پلاگین‌ها هم بسته‌های زمان‌اجرا هستند و **ایجنت باید بتواند همهٔ اجزای قابل‌تغییر را ویرایش، اعمال و در صورت خرابی برگرداند** (بخش ۳٫۵).

**اپ مرجع:** `leverpol9797/ai-shop-manager` (اندروید Kotlin/Compose، ۸ ماژول Gradle، موتور KMP Agent Runtime). این ریپو فقط برای خواندن و مقایسه است؛ بازنویسی اینجاست.

**وضعیت (پایان فاز ۲۰):** فازهای ۰ تا ۱۰ و ۱۴ تا ۲۰ در کد پیاده شده‌اند:
`kernel` نهایی، `host` با نصب/امضا/rollback/doctor، runtime WASM روی wasmtime با
ABI سازگار Extism، storage native (`shop.db`) در فاز ۱۸، `model-openai` و
`agent` با پل سرویس (`host_call_service`)، پلاگین‌های ابزار، `mcp`،
`store-woo` (تأییدشده روی فروشگاه واقعی `rustshop.kesug.com`)، `zenproxy`
(WASM) و `host-android` (JNI/Keystore). در نسل ۲، `core` به‌صورت WASM
قابل‌به‌روزرسانی با A/B و boot probe `/live`، UI روی دیسک با `uiReady` watchdog،
کاتالوگ v2 با کانال‌های stable/dev و مدیر بسته، و پوستهٔ WebView بدون
plugin/ui/core در APK پیاده شده‌اند. فاز ۱۹ امنیت/عیب‌یابی/e2e را اضافه کرد:
گیت تأیید دومرحله‌ای برای نوشتن‌های حساس، پل سرویس fail-closed، `plugin.invoke`
فقط‌خواندنی، `plugin.rollback`، `logs.read`/`GET /logs`، و audit پوسته/APK در
CI. فاز ۲۰ نیز پلاگین `tool-fs` را کامل کرد (همهٔ ابزارهای فایل روی host
function `fs` با workspace محدود)، صفحهٔ «فایل‌ها» را به UI اضافه کرد و export
به Downloads را از طریق پل JNI/MediaStore پیاده کرد. **تست‌ها/CI/دستگاه پس از
تغییرات فاز ۱۹ و ۲۰ توسط عامل توسعه اجرا نشده‌اند؛ فقط `rustfmt --check`،
`node --check` و بررسی YAML/متن انجام شده است.** `ui.screenshot` همچنان
اختیاری و پیاده‌نشده است. فازهای ۱۲ (`gateway-telegram`)، ۱۳ (`apps/server`) و
۲۱ (Aether) باقی مانده‌اند؛ فاز ۸ فقط اتصال به سرور MCP واقعی را کم دارد.

**مدیریت پلاگین در زمان اجرا:** `PluginRouter` حالا بدون بیلد دوباره و بدون
ری‌استارت، بسته‌ها را نصب/حذف/فعال/غیرفعال/بارگذاری مجدد می‌کند. `GET /plugins`
وضعیت واقعی هر بسته را برمی‌گرداند (`loaded` / `disabled` / `failed` همراه با
نسخه و خطای بارگذاری) و مسیرهای `POST /plugins/install` (از `archive_base64`،
`url` یا `dir`)، `POST /plugins/reload`، `POST /plugins/{id}/enable|disable` و
`DELETE /plugins/{id}` روی پل HTTP اضافه شدند. خطای یک بسته (مانیفست خراب یا نبود
wasm) دیگر بوت را متوقف نمی‌کند؛ همان بسته با وضعیت `failed` گزارش می‌شود و سرور
حتی با صفر پلاگین بالا می‌آید تا نصب/تعمیر از همان مسیر انجام شود. همین عملیات
به‌صورت سرویس میزبان `plugin` (`plugin.list/install/uninstall/enable/disable/reload/rollback`
و `plugin.invoke`) منتشر می‌شود. از فاز ۱۹ همهٔ مسیرهای مدیریتی HTTP
(`POST /plugins/install`، `POST /plugins/reload`، `POST /plugins/{id}/enable|disable`،
`DELETE /plugins/{id}`) پشت گیت تأیید `package.plugin.*` هستند و پل سرویس برای
نوشتن‌ها و مدیریت پلاگین fail-closed است؛ ایجنت می‌تواند `plugin.list` و
`plugin.invoke` فقط‌خواندنی را صدا بزند اما نصب/حذف/فعال‌سازی/rollback فقط از
HTTP با توکن تأیید کاربر انجام می‌شود.

**توزیع پلاگین‌ها بیرون از APK:** خود APK هیچ بستهٔ پلاگینی ندارد و فقط پوستهٔ
Kotlin و هسته/میزبان Rust (`libhost_android.so`) را در خود دارد. CI هر پلاگین
WASM را جداگانه برای `wasm32-wasip1` می‌سازد و به شکل `<id>.zip` (شامل
`plugin.toml` و `plugin.wasm`) همراه با `catalog.json` روی ریلیز غلتان `plugins`
گیت‌هاب (`releases/download/plugins/...`) منتشر می‌کند؛ در هر مدخل کاتالوگ
`sha256` بسته هم آمده تا میزبان پیش از باز کردن آرشیو آن را بررسی کند.
صفحهٔ پلاگین‌ها در پوستهٔ Kotlin همین کاتالوگ را می‌خواند و هر پلاگین را با
`POST /plugins/install` (به‌همراه `sha256`) در زمان اجرا نصب/به‌روزرسانی/بازنصب
می‌کند؛ نصب دستی از URL نیز هست. نصب تازه با صفر پلاگین بالا می‌آید و همهٔ
قابلیت‌ها (فروشگاه، مدل، ایجنت، ابزارها) از همین مسیر نصب و حذف می‌شوند.

**معماری نسل ۲ (پیاده‌شده تا فاز ۱۹):** پوستهٔ APK یک WebView + موتور native
باریک است (`wasmtime` مستقیم + host functionها + JNI)؛ مغز (`core.wasm`: kernel +
رجیستری + مدیر پلاگین + روتر HTTP + گیت تأیید)، رابط کاربری (فایل‌های `ui/` با
Preact+htm بدون بیلد) و پلاگین‌ها بسته‌های کاتالوگ‌اند. APK فقط `boot.html`،
چهار فایل Kotlin و دو کتابخانهٔ native دارد. جزئیات و فازهای ۱۴ تا ۱۹ در
بخش‌های ۳٫۵ و ۴ آمده است.

---

## ۰. اصل حاکم: هسته فقط رجیستری است

هسته (`crates/kernel`) هیچ منطق دامنه‌ای ندارد. نه ایجنت، نه کلاینت مدل، نه ابزار، نه فروشگاه، نه شبکه، نه ذخیره‌سازی و نه async runtime. فقط این چهار مسئولیت:

1. **رجیستری سرویس‌ها:** ثبت و یافتن سرویس با نام و نسخه (`provide` / `require`).
2. **رجیستری پلاگین‌ها:** manifest، شناسه، نسخه، وابستگی‌ها، فعال/غیرفعال، چرخهٔ عمر.
3. **مجوز قابلیت‌ها:** هر پلاگین فقط capabilityهای صریح را می‌گیرد.
4. **رویدادها:** `loaded` / `started` / `stopped` / `failed` برای لاگ و عیب‌یابی.

اگر کدی به I/O، شبکه، مدل، ابزار یا UI نیاز دارد، جای آن **پلاگین** است، نه kernel.

```rust
pub trait Service: Send + Sync + 'static {}

impl Registry {
    pub fn provide<T: Service>(&self, name: &str, version: Version, service: Arc<T>) -> Result<()>;
    pub fn require<T: Service>(&self, name: &str) -> Result<Arc<T>>;
    pub fn register(&self, manifest: Manifest) -> Result<PluginId>;
    pub fn grant(&self, plugin: PluginId, capability: Capability) -> Result<()>;
    pub fn start(&self, plugin: PluginId) -> Result<()>;
}
```

**قاعدهٔ بوت‌استرپ:** `host` برای بالا آوردن اولین پلاگین به یک runtime پایه نیاز دارد؛ این runtime بوت‌استرپ در `host` تعبیه می‌شود و بعد از بالا آمدن، خودِ runtime هم می‌تواند به‌صورت پلاگین جایگزین شود.

**تست معماری (در CI):** `cargo tree -p kernel` فقط وابستگی‌های خالص (مثل `serde`/`semver`/`thiserror`) را نشان دهد؛ هر کلمه از `agent`، `openai`، `woo`، `reqwest`، `tokio` در سورس kernel وجود نداشته باشد.

---

## ۱. شواهد بررسی‌شده (دسامبر ۲۰۲۶)

| موضوع | پروژه | ستاره | نتیجهٔ بررسی برای ما |
|---|---|---|---|
| پلاگین WASM | [extism](https://github.com/extism/extism) | ۵٬۸۹۱ | لایهٔ سندباکس روی wasmtime؛ بهترین گزینه برای «همه‌چیز پلاگین» |
| runtime WASM | [wasmtime](https://github.com/bytecodealliance/wasmtime) | ۱۹٬۰۳۴ | اندروید رسماً پشتیبانی می‌شود ولی «کم‌آزمایش»؛ باید روی CI واقعاً بیلد شود |
| async | [tokio](https://github.com/tokio-rs/tokio) | ۳۴٬۱۹۵ | پایهٔ شبکه/فرآیند در host و پلاگین‌های native |
| MCP | [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | ۴٬۲۷۲ | رسمی و فعال؛ کلاینت MCP به‌صورت پلاگین |
| کلاینت LLM | [rig](https://github.com/0xPlaygrounds/rig) | ۹٬۵۳۰ | فعال؛ ولی مسیر OpenAI-compatible را خودمان هم با `reqwest` می‌زنیم |
| کلاینت LLM | [rust-genai](https://github.com/jeremychone/rust-genai) | ۹۸۱ | چند-پرووایدری؛ گزینهٔ جایگزین برای پلاگین مدل |
| ایجنت Rust | [chidori](https://github.com/ThousandBirdsInc/chidori) | ۱٬۳۷۱ | durable/resumable؛ الگوی خوب برای پلاگین ایجنت |
| ایجنت Rust | [mobius](https://github.com/citizenhicks/mobius) | ۷۰۱ | کوچک و embedded؛ نزدیک‌ترین فلسفه به درخواست ما |
| Node کامل | [nodejs-mobile](https://github.com/nodejs-mobile/nodejs-mobile) | ۸۹۹ | بررسی شد ولی **حذف شد** (تصمیم کاربر)؛ zenproxy به‌جای آن بازنویسی WASM می‌شود |
| JS سبک | [deno](https://github.com/denoland/deno) | ۱۰۹٬۱۶۷ | Rust؛ برای اندروید باید خودمان بیلد کنیم؛ deno_core برای پلاگین JS |
| JS سبک | [rquickjs](https://github.com/DelSkayn/rquickjs) | ۱٬۰۹۲ | اتصال Rust به QuickJS؛ سبک ولی بدون Node |
| ووکامرس | [WooCommerce REST API](https://woocommerce.github.io/woocommerce-rest-api-docs/) | — | REST استاندارد `wp-json/wc/v3` با Basic Auth (consumer key/secret)؛ پلاگین ما فقط همین HTTP را می‌زند |

## ۲. تصمیم‌های معماری

| موضوع | تصمیم | دلیل |
|---|---|---|
| زبان هسته | Rust (edition 2024، آخرین stable) | ایمنی، async، native اندروید |
| **هسته** | **فقط رجیستری (`kernel`)، بدون I/O و بدون دامنه** | **خواست کاربر؛ هر قابلیت پلاگین** |
| چارچوب اپ اندروید | پوستهٔ باریک Kotlin + WebView؛ UI بستهٔ بدون‌بیلد Preact+htm روی دیسک؛ موتور native Rust از طریق JNI | UI باید زمان اجرا و توسط ایجنت قابل ویرایش باشد؛ UI کامپایل‌شده داخل APK قفل می‌شود (فاز ۱۴) |
| مرز پلاگین | WASM با **wasmtime مستقیم** (حذف تدریجی extism در فاز ۱۶) + host functionهای capability-based | موتور استاندارد Rust، یک لایه کمتر، AOT/precompile، سندباکس واقعی |
| ایجنت | پلاگین `agent` (حلقهٔ نوبت، registry ابزار، تأیید، نشست) | قابل حذف/تعویض/آپدیت بدون بیلد |
| کلاینت مدل | پلاگین `model-openai` (WASM؛ transport از طریق `host_http`، تایپ‌ها الگوبرداری از `async-openai`، کلید از `host_secret`؛ [rig](https://github.com/0xPlaygrounds/rig) اختیاری) | بدون crate شبکه در خود پلاگین؛ همان capabilityهای `http`/`secrets` |
| MCP | پلاگین `mcp` با [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | رسمی |
| **ووکامرس** | **پلاگین `store-woo` (WASM) که سرویس `store` و ابزارهای فروشگاه را فراهم می‌کند؛ کلیدها در Keystore، HTTP فقط به دامنهٔ فروشگاه** | **بدون بیلد قابل نصب/آپدیت است و اگر خاموش باشد اپ باز می‌شود** |
| ذخیره‌سازی | SQLite به‌عنوان host function پایه در موتور native (rusqlite)؛ جایگزین WASM اختیاری؛ sidecar فقط برای سرور/دسکتاپ | روی اندروید W^X اجرای باینری دانلودی را منع می‌کند؛ storage زیرساخت پایه است (فاز ۱۸) |
| تنظیمات/کلیدها | Keystore اندروید از طریق پوسته Kotlin؛ در Rust فقط trait | کلید هرگز در Rust یا فایل‌های معمولی نماند |
| اجرای zenproxy | **پلاگین WASM: بازنویسی پل OpenAI-compatible در Rust** (تصمیم کاربر: nodejs-mobile حذف شد) | بدون زمان‌اجرای Node روی اندروید؛ سندباکس واقعی؛ جایگزین‌ها: rquickjs (JS درون‌فرآیند) یا sidecar با باینری node بسته‌بندی‌شده (محدودیت exec اندروید باید راستی‌آزمایی شود) |
| aether | **Aether واقعی (userspace WARP: MASQUE/WireGuard، بدون TUN/root):** روی اندروید باینری native arm64 داخل APK (`lib/arm64-v8a/aether`) با supervisor در موتور native؛ config از `filesDir/aether/aether.conf`؛ همهٔ ترافیک خارجی هارنس از پروکسی SOCKS5/HTTP آن عبور می‌کند. روی سرور/دسکتاپ sidecar قابل نصب. (فاز پایانی ۲۱؛ جایگزین فرض قبلی VpnService) | پلاگین `dsh-aether` روی همین Aether کاربر‑فضایی کار می‌کند؛ W^X اجرای باینری از nativeLibraryDir خود APK را مجاز می‌داند؛ config بدون APK قابل تغییر است |
| UI | WebView + Preact + htm؛ فایل‌های استاتیک بدون بیلد در `<filesDir>/ui` به‌صورت بستهٔ `ui.zip` از کاتالوگ | تغییر ظاهر بدون بیلد APK و قابل ویرایش توسط ایجنت؛ reload با WebView (فاز ۱۴–۱۵) |
| بسته‌های زمان اجرا | `core` (kernel + روتر + مدیر پلاگین)، `ui` و `plugin`ها همه zipهای هش‌دار/امضاشده در کاتالوگ v2 با کانال `stable` و `dev` | هر چیزی بالای موتور native بدون APK قابل تعویض است (فاز ۱۶–۱۷) |
| اصل ویرایش‌پذیری ایجنت | در پایان هر فاز، ایجنت باید همهٔ اجزای قابل‌تغییر همان فاز را بخواند، ویرایش کند، اعمال کند و در صورت خرابی برگرداند (نوشتن حساس با تأیید کاربر، خرابی با برگشت خودکار) | خواست کاربر: ایجنت مثل محیط DSH باید همه‌جا را ویرایش و عیب‌یابی کند (بخش ۳٫۵) |

## ۳. ساختار crateها

```
rust-ai-shop/
  Cargo.toml            (workspace)
  crates/
    kernel/             # فقط رجیستری: سرویس، پلاگین، capability، رویداد (no I/O)
    core/               # (جدید فاز ۱۶) بستهٔ WASM مغز: kernel + روتر + مدیر پلاگین؛ از host/src/serve.rs منتقل می‌شود
    host/               # باینری/کتابخانهٔ بوت (CLI/سرور/دسکتاپ) + سایدکار؛ host functionهای موتور
    host-android/       # JNI (cdylib) — فقط موتور native: wasmtime + host functionها + Keystore
  ui/                   # (فاز ۱۴) UI بدون بیلد: index.html، app.js، style.css، theme.json، vendor/ (Preact+htm)
  scripts/
    plugin-catalog.py   # بسته‌بندی zipها + کاتالوگ v1 (سازگاری) و catalog v2 با kindهای core/ui/plugin
  plugins/
    runtime-wasm/       # سندباکس WASM (wasmtime؛ extism تا فاز ۱۶) - پیاده‌سازی PluginRuntime
    runtime-native/     # مدیریت sidecarهای native فقط سرور/دسکتاپ (aether و غیره)
    # (این دو runtime فعلاً در crates/host/src/runtime.rs و
    #  crates/host/src/sidecar.rs پیاده شده‌اند؛ plugins/runtime-* برای
    #  جداکردن به‌صورت پلاگین، بعداً ساخته می‌شود)
    # همهٔ runtimeها قرارداد PluginRuntime را در plugin-sdk/src/runtime.rs پیاده می‌کنند
    # (Module، Sandbox، RuntimeServices، PluginInstance)؛ موتور جدید = پیاده‌سازی جدید، نه تغییر هسته
    config/             # خواندن تنظیمات
    storage-sqlite/     # پایگاه داده و لاگ
    model-openai/       # کلاینت مدل سازگار با OpenAI
    agent/              # حلقهٔ ایجنت، turn، approval، session
    tool-fs/            # ابزار فایل: خواندن آزاد (در محدودهٔ پروژه)، نوشتن فقط با fs
    tool-shell/         # اجرای shell با تأیید
    tool-logs/          # خواندن لاگ ساختاریافته
    tool-system/        # وضعیت سیستم/منابع
    mcp/                # کلاینت MCP
    store-woo/          # پلاگین ووکامرس: سرویس `store` + ابزارهای فروشگاه
      manifest.toml     # id = "store-woo"، provides = ["store"]، requires = ["http"، "secrets"، "log"]
      src/
        client.rs       # REST `wp-json/wc/v3`: products، orders، customers، coupons، reports
        tools.rs        # ابزارهای ایجنت: store.products.list/get/create/update، store.orders.list/get/update_status، ...
        models.rs       # Product، Order، Customer، Coupon (serde)
    zenproxy/           # پلاگین native: zenproxy روی Node
    aether/             # (فاز ۲۱ پایانی) کنترلر/config/UI aether؛ باینری native Aether در APK یا sidecar سرور/دسکتاپ
    gateway-telegram/   # درگاه پیام‌رسان (نمونه)
    ui/                 # (فاز ۱۵) ابزارهای ویرایش UI برای ایجنت: ui.list/read/write/apply/rollback
  apps/
    android-kotlin/     # پوستهٔ باریک Kotlin + WebView (فاز ۱۴)
    server/             # باینری اختیاری Ubuntu VPS
```

**قواعد وابستگی:** `kernel` به هیچ crate داخلی وابسته نیست. پلاگین‌ها فقط به `kernel` (و کتابخانه‌های خودشان) وابسته‌اند. `host` به `kernel` وابسته است. هیچ پلاگینی به `host` وابسته نیست. `host-android` فقط نقاط ورود JNI را صادر می‌کند.

## ۳٫۵. معماری نسل ۲: پوستهٔ ثابت + بسته‌های قابل‌ویرایش

### سه لایه

1. **لایهٔ ثابت (APK، فقط با بیلد APK عوض می‌شود):**
   - پوستهٔ باریک Kotlin/Java: یک `MainActivity` + `WebView` + `AndroidBridge` با توابع باریک (`token()`، `uiReady(version)`، `reload()`، `start/stop` موتور، `secrets`/Keystore و `boot.*`) + صفحهٔ `boot.html` برای بازیابی/نصب اولیه. هیچ API دامنه‌ای از JNI عبور نمی‌کند.
   - **باینری ثابت Aether (فاز ۲۱، فاز پایانی):** `aether` arm64 (userspace WARP، بدون TUN) در `lib/arm64-v8a/` داخل APK، supervised توسط موتور native؛ config در `filesDir/aether/aether.conf`. این تنها باینری غیرموتور داخل APK است و با APK به‌روز می‌شود.
   - موتور native Rust (`libhost_android.so`، همان نام فعلی): `wasmtime` مستقیم (بدون extism) + host functionهای پایه:
     `http` (کلاینت با allowlist)، `storage`/`kv` (SQLite)، `fs` (محدود به scope)، `secrets` (Keystore)، `log`، `clock`، `ui.reload`؛ `process` فقط هدف سرور/دسکتاپ.
   - هیچ منطق دامنه، هیچ پلاگین، هیچ UI و هیچ core در APK نیست؛ تنها استثنا باینری ثابت Aether (فاز ۲۱، فاز پایانی) است.
   - پوستهٔ HTTP روی `127.0.0.1:8080` در موتور native می‌ماند؛ گوش‌دادن/خواندن درخواست و پاسخ استریمی در native است و هر درخواست به تابع صادرشدهٔ `core` (`handle_http`) پاس داده می‌شود.

2. **لایهٔ بسته‌های زمان اجرا (از کاتالوگ v2):**
   - `core` (`core.zip`: `core.toml` + `core.wasm`): `kernel` + رجیستری + مدیر پلاگین + روتر HTTP + سرویس مدیر پلاگین. دو نسخهٔ A/B با health check و برگشت خودکار.
   - `ui` (`ui.zip`): `index.html`، `app.js` (Preact + htm)، `style.css`، `theme.json`، `vendor/` و `version`؛ **بدون بیلد** (Node/Vite لازم نیست؛ بیلد فقط zip کردن است).
   - `plugin`ها (`<id>.zip`: `plugin.toml` + `plugin.wasm`): ایجنت، مدل، فروشگاه، ابزارها، `ui` و بقیه.
   - کاتالوگ v2: `{"schema":2,"channel":"stable|dev","packages":[{"id","kind":"core|ui|plugin","version","sha256","size","url","roles","requires"}]}`؛ `sha256` هر بسته پیش از نصب بررسی می‌شود.

3. **لایهٔ دیسک (در `filesDir` اپ):**
```
filesDir/
  core/current/ (core.toml, core.wasm)   core/previous/    core/version
  plugins/<id>/ (plugin.toml, plugin.wasm)
  ui/ (index.html, app.js, style.css, theme.json, vendor/, version, candidate/, previous/)
  data/shop.db (SQLite موتور native)
  ui-state.json (نسخهٔ تأییدشده/سلامت UI)
```

**مرزبندی دقیق `core.wasm` و native:**

| جزء | کجا | توضیح |
|---|---|---|
| `kernel` (رجیستری، traitها، capabilityها، رویدادها) | داخل `core.wasm` (کتابخانهٔ Rust) | بدون I/O؛ ماژول جداگانه نیست |
| منطق فعلی `crates/host`: `serve.rs`، روتر HTTP، مدیر پلاگین، کاتالوگ/نصب/reload/حذف، routeها | داخل `core.wasm` | core تابع `handle_http` را export می‌کند و منطق مسیرها را دارد |
| مدیریت پلاگین (سیاست/تصمیم/وضعیت/rollback) | داخل `core.wasm` | اجرای واقعی ماژول و ساخت Instance در موتور native انجام می‌شود |
| `storage` (SQLite) | **native** (host function) | دیتابیس و دسترسی واقعی در موتور native با `rusqlite`؛ core/پلاگین‌ها از طریق capability `storage`/`kv` صدایش می‌زنند |
| موتور `wasmtime`، listener HTTP، JNI/Keystore، host functionهای `http`/`fs`/`secrets`/`log`/`clock`/`ui.reload` | **native** | «Debian» ثابت؛ فقط با APK عوض می‌شود |
| بوت/health/A-B خود `core` | **native** (bootstrap) | چون core خراب نمی‌تواند خودش را برگرداند؛ core فقط بستهٔ جدید را در slot دیگر نصب و درخواست restart می‌دهد |
| پلاگین‌ها (`agent`، `store-woo`، `tool-fs`، ...) | هر کدام یک `plugin.wasm` جدا | core آن‌ها را load و مدیریت می‌کند |

**«ویرایش host» یعنی چه:** فقط بخشی از `crates/host` که به `core.wasm` منتقل می‌شود (روتر HTTP، مدیر پلاگین/بسته) با «ویرایش سورس در ریپو → بیلد CI → `core.zip` → کاتالوگ → نصب/rollback از اپ» تغییر می‌کند؛ ایجنت داخل گوشی Rust کامپایل نمی‌کند و فقط بستهٔ ساخته‌شده یا فایل‌های UI را اعمال می‌کند. موتور native (`wasmtime`، host functionها، listener، JNI/Keystore) و هر sidecar کد native‌اند: روی اندروید فقط داخل APK اجرا می‌شوند و تغییرشان = ویرایش سورس در ریپو + بیلد APK جدید + نصب مجدد؛ روی سرور/دسکتاپ sidecar یک فایل اجرایی روی دیسک است و بدون APK نصب/آپدیت/حذف می‌شود.

### جریان‌ها

- **بوت:** موتور native بالا می‌آید → اگر `core` نیست یا هر دو slot خراب است، `boot.html` صفحهٔ نصب/تعمیر را نشان می‌دهد (دریافت کاتالوگ v2 و نصب `core`/`ui`) → `core` فعلی اجرا می‌شود → `handle_http` روتر و مدیر پلاگین را می‌سازد → پلاگین‌های `filesDir/plugins` را load می‌کند → `GET /ui/*` را از `filesDir/ui` سرو می‌کند.
- **UI:** WebView آدرس `http://127.0.0.1:8080/ui/index.html` را باز می‌کند؛ توکن را از `android.token()` می‌گیرد و با `fetch` به روتر localhost وصل می‌شود؛ پس از اولین رندر `android.uiReady(version)` را صدا می‌زند.
- **آپدیت:** کاتالوگ v2 (کانال `stable` یا `dev`) → دانلود بسته + بررسی `sha256` → نصب اتمیک → فعال‌سازی → health → در صورت خرابی برگشت به `previous`.

### شاهراه واحد HTTP (`host::serve`) و مرز JNI

**همهٔ ارتباطات HTTP از یک شاهراه عبور می‌کند:** فقط یک listener روی `127.0.0.1:8080` در موتور native وجود دارد و هر درخواست — از WebView/UI، از CLI/ایجنت، از پلاگین‌ها و از تونل دیباگ — به تابع `handle_http` بستهٔ `core` (که منطق `host::serve::PluginRouter` امروز در آن قرار دارد) می‌رسد. احراز هویت (Bearer)، CSP/مبدأ، لاگ، گیت تأیید و محدودیت نرخ یک‌بار در همین شاهراه اعمال می‌شوند. در نسل ۲، منطق `host::serve` به `core.wasm` منتقل می‌شود ولی listener و I/O شبکه در native می‌ماند. تماس‌های خروجی (ووکامرس، مدل) از شاهراه نیستند؛ از host function `http` با allowlist انجام می‌شوند.

**Kotlin ↔ برنامه:**
- **داده و منطق (APIها، چت، ابزارها، پلاگین‌ها، UI):** از **همین شاهراه HTTP** با `Authorization: Bearer <token>`. پوستهٔ Kotlin هیچ‌وقت مستقیماً توابع دامنه یا `PluginRouter` را صدا نمی‌زند.
- **JNI فقط برای کنترل باریک موتور و چیزهایی که WebView/JS به آن دسترسی ندارد:** `start/stop` موتور native، `token()`، `uiReady(version)`، `reload()`، `secrets`/Keystore، و `boot.*` (وضعیت/نصب بسته وقتی core هنوز بالا نیامده). وقتی core بالاست، حتی نصب بسته هم از HTTP انجام می‌شود.
- **توکن** در هر اجرا به‌صورت تصادفی توسط native ساخته و از طریق JNI به پوسته و از آن به JS تزریق می‌شود؛ listener فقط روی loopback bind می‌شود.
- در حالت نبود/خرابی core، `boot.html` از یک مسیر حداقلی native (JNI `boot.*` یا endpoint موقت `/boot/*` روی همان listener) برای دریافت کاتالوگ و نصب `core`/`ui` استفاده می‌کند و بعد از سلامت core به شاهراه عادی برمی‌گردد.

### aether: تونل کاربر‑فضایی WARP و شبکهٔ واحد هارنس

**مبنا (پلاگین `dsh-aether`):** Aether یک کلاینت Cloudflare WARP کاربر‑فضایی (Rust؛ MASQUE روی HTTP/2 یا HTTP/3 و WireGuard) است که **بدون root و TUN** کار می‌کند و پروکسی SOCKS5 (`127.0.0.1:1819`) و HTTP CONNECT (`127.0.0.1:1820`) محلی می‌دهد. پلاگین DSH پروسه را supervise می‌کند، `fetch` هارنس را از پروکسی عبور می‌دهد، متغیرهای پروکسی شل را تنظیم می‌کند و API کنترل `/aether/api` + کارت تنظیمات دارد.

**در اپ ما:**

- **باینری:** نسخهٔ arm64 Aether در APK داخل `lib/arm64-v8a/aether` بسته‌بندی می‌شود؛ چون از `nativeLibraryDir` خود APK اجرا می‌شود، W^X مشکلی ندارد. به‌روزرسانی این باینری = APK جدید (فاز ۲۱، فاز پایانی). این تنها باینری دامنه‌ای ثابت در APK است.
- **Supervisor در موتور native:** موتور native (نه Kotlin) پروسه را با args ساخته‌شده از `filesDir/aether/aether.conf` اجرا می‌کند؛ داده/هویت در `filesDir/aether/data` با دسترسی خصوصی؛ لاگ محدود؛ `start/stop/restart/status/health`؛ auto-start اختیاری. کلیدهای config: `protocol` (masque/wg/...)، `carrier` (h2/h3)، `scan_mode`، `family`، `noize`، `extra_args`، `socks_port=1819`، `http_port=1820`، `shim_port`/off، `require_aether=true`، `allow_direct_bootstrap=false`، `upstream_url`.
- **مسیریابی اجباری همهٔ ترافیک هارنس:** host function `http` (تنها راه خروج شبکه برای core و پلاگین‌ها) همیشه از پروکسی HTTP CONNECT یا SOCKS5 مربوط به Aether استفاده می‌کند؛ DNS از طریق پروکسی (remote resolve) تا نشت نکند؛ `localhost`/`127.0.0.1`/`::1` فقط برای UI↔core، خود پروکسی و localStorage استثنا هستند. پلاگین‌ها هیچ سوکت خامی ندارند. هر پروسهٔ فرزند (سرور/دسکتاپ) `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY=http://127.0.0.1:1820` و `NO_PROXY=localhost,127.0.0.1,::1` می‌گیرد.
- **Fail-closed:** با `require_aether=true` (پیش‌فرض)، اگر Aether در حال اجرا/سالم نباشد هر درخواست خارجی با خطای ساختاریافته رد می‌شود (نه direct). UI/loopback و `boot.html` سالم می‌مانند. تنها مسیر مستقیم، اتصال خود Aether به گیت‌وی WARP و در صورت اجازهٔ صریح `allow_direct_bootstrap` دانلود بسته‌های ترمیم است.
- **کنترل و ویرایش‌پذیری:** API `GET /aether/api` و `POST /aether/api` با actionهای `start/stop/restart/shim-start/shim-stop/status`؛ صفحهٔ تنظیمات Aether در UI (Preact)؛ ابزارهای ایجنت `aether.status/start/stop/restart/config.get/config.set`؛ فایل config روی دیسک با `tool-fs`/UI قابل ویرایش و با restart اعمال می‌شود — بدون APK. خود باینری ثابت است.
- **پوشش همهٔ اجزا:** `model-openai`، `store-woo`، `mcp`، `tool-http`، `zenproxy`، `gateway-telegram`، مدیر بسته/کاتالوگ — همه از host function `http` استفاده می‌کنند و در نتیجه از Aether عبور می‌کنند.
- **سرور/دسکتاپ:** Aether می‌تواند به‌صورت sidecar معمولی (نصب/حذف از کاتالوگ/URL با manifest امضاشده) یا با همان supervisor اجرا شود؛ روی اندروید فقط باینری داخل APK.

### اصل ویرایش‌پذیری ایجنت (شرط پذیرش در همهٔ فازها)

**هیچ فازی پذیرفته نیست مگر اینکه در پایان آن، ایجنت بتواند همهٔ اجزای قابل‌تغییر معرفی‌شده در آن فاز را بخواند، ویرایش کند، اعمال کند و در صورت خرابی برگرداند.**

| جزء | ایجنت چه می‌تواند بکند | ابزار/مسیر | تأیید | برگشت |
|---|---|---|---|---|
| فایل‌های UI (`filesDir/ui/**`) | خواندن، نوشتن در `candidate/`، اعمال، reload، rollback | پلاگین `ui`: `ui.list/read/write/apply/rollback/status` + host function `ui.reload`؛ `apply/rollback` از HTTP `/call` | `apply` و `rollback` با تأیید کاربر | خودکار: اگر `uiReady` ظرف ۵ ثانیه نیامد → `previous` |
| تم/کانفیگ (`theme.json`, `config`) | خواندن/تغییر (رنگ، فونت، اندازه، ترتیب صفحه‌ها) | `ui.write` روی `theme.json` (فقط `candidate/`) یا config | تغییرات مؤثر روی UI با تأیید | مقدار قبلی در `previous/` |
| پلاگین‌ها (`filesDir/plugins/**`) | نصب از کاتالوگ/URL/base64/dir، آپدیت، reload، فعال/غیرفعال، حذف، rollback | خواندن: `plugin.list/plugin.invoke` (فقط‌خواندنی)؛ مدیریت: HTTP `/plugins/*` (`package.plugin.*`)؛ `plugin.rollback` | نصب/حذف/غیرفعال‌سازی/تغییر وضعیت با تأیید | backupهای `.backup` + history |
| `core` (`filesDir/core/**`) | نصب/آپدیت از کانال `dev`/`stable`، فعال‌سازی، rollback | HTTP `/packages/core/install|rollback` و `/packages/channel|catalog` (`package.core.*`، `package.channel/catalog`) | آپدیت/rollback core با تأیید | A/B + health check + برگشت خودکار |
| `ui` به‌عنوان بسته (`filesDir/ui`) | نصب/آپدیت از کاتالوگ، جایگزینی کامل، rollback | HTTP `/packages/ui/install|rollback` (`package.ui.*`) | آپدیت/rollback UI با تأیید | `ui/previous` + `uiReady` |
| کد منبع در ریپو (توسعه) | خواندن، ویرایش، تست، بیلد، commit/push (در همین محیط توسعه) | `tool-fs`، `tool-shell` (scope ریپو) | نوشتن حساس طبق سیاست `fs` | git |
| لاگ‌ها (`host.log.jsonl`, `/logs`) | خواندن برای عیب‌یابی | `tool-logs` / `GET /logs` | لازم نیست | — |
| دادهٔ SQLite (`shop.db`) | خواندن/نوشتن از طریق ابزار storage | `storage.*` (فاز ۱۸) | نوشتن/حذف با تأیید | backup/transaction |

**مرز غیرقابل‌ویرایش در دستگاه:** خود باینری موتور native و پوستهٔ APK (همان «Debian»). ایجنت در ریپو می‌تواند کد آن‌ها را هم ویرایش کند و CI APK جدید می‌سازد، ولی روی گوشی نمی‌شود آن‌ها را زمان اجرا عوض کرد. **مقادیر خام رازها** (consumer key/secret، کلید مدل) خواندنی نیستند؛ فقط نوشتن/چرخش آن‌ها از طریق `secrets.set` مجاز است. این دو استثنا در همهٔ فازها ثابت‌اند.

**پل سرویس fail-closed (فاز ۱۹):** ایجنت داخل `tool_call` فقط می‌تواند خواندن‌ها را از طریق
`host_call_service` انجام دهد. نوشتن‌های حساس (storage write، `ui.apply/rollback`،
مدیریت پلاگین) از پل سرویس `ApprovalDenied` می‌دهند، چون پل نمی‌تواند توکن تأیید
بسازد یا مصرف کند؛ این عملیات فقط از HTTP (`POST /call` با توکن top-level،
`/plugins/*`، `/packages/*`) با تأیید کاربر انجام می‌شوند. `plugin.invoke` نیز
فقط ابزار/route غیرنوشتنی را اجرا می‌کند. `ui.screenshot` اختیاری است و هنوز
پیاده‌سازی نشده است.

### پلاگین ووکامرس (`store-woo`) در یک نگاه

- **نوع:** WASM (wasmtime؛ تا فاز ۱۶ extism) تا سندباکس شود؛ فقط با capabilityهای `http(["<دامنهٔ فروشگاه>"])`، `secrets`، `kv`، `storage` و `log`.
- **سرویس‌ها:** `store` (تایپ مشترک در `kernel`/crate مشترک) برای استفادهٔ سایر پلاگین‌ها و `store-tools` برای ابزارهای ایجنت.
- **وریانت‌ها:** خواندن محصولات/سفارش‌ها/مشتری‌ها/کوپن‌ها/گزارش‌ها؛ ساخت و ویرایش محصول؛ تغییر وضعیت سفارش؛ آپلود تصویر.
- **اعتبارنامه:** consumer key/secret هرگز در پلاگین یا فایل نیست؛ از طریق trait `Secrets` در پوستهٔ Kotlin از Keystore خوانده می‌شود.
- **شبکه:** فقط دامنهٔ فروشگاهی که کاربر تنظیم کرده؛ هیچ آدرس دیگری مجاز نیست.
- **نوشتن:** هر عملیات تغییردهنده (ساخت/ویرایش/حذف) پیش از اجرا تأیید کاربر با hash آرگومان‌ها می‌خواهد.
- **حذف:** با uninstall پلاگین، اپ باید بدون خطا باز شود؛ هیچ کد ووکامرس در هسته یا host نیست.

### مدیریت فایل: `fs` در موتور native + پلاگین `tool-fs` + پل باریک Kotlin

1. **دسترسی واقعی فایل (host function `fs` در موتور native Rust):** هیچ پلاگین/WASM مستقیماً به دیسک دسترسی ندارد. `fs` با scope صریح (مثلاً `workspace`، `ui`، `plugins`، `core`، `uploads`) کار می‌کند؛ canonicalize مسیر، جلوگیری از `..`/symlink escape، نوشتن اتمیک (`tmp`+rename)، quota و لاگ. روی اندروید ریشه‌ها داخل `filesDir` هستند (حافظهٔ خصوصی اپ، بدون مجوز حافظه)؛ روی سرور/دسکتاپ از `--workspace`.
2. **پلاگین `tool-fs` (WASM، از کاتالوگ):** همهٔ ابزارهای مدیریت فایل را به ایجنت می‌دهد: `fs.read`، `fs.write`، `fs.edit`، `fs.list`، `fs.search`، `fs.mkdir`، `fs.move`، `fs.copy`، `fs.delete`، `fs.stat`؛ و routeهای `/files/*` روی شاهراه HTTP برای صفحهٔ «فایل‌ها» در UI (مرور، خواندن، ویرایش، آپلود/دانلود، حذف). خواندن آزاد در scope، نوشتن با `fs` grant، `delete`/بازنویسی با تأیید دو مرحله‌ای و لاگ. ارتقای قابلیت‌ها/اضافه‌کردن ابزار جدید = آپدیت پلاگین از کاتالوگ، بدون APK.
3. **صفحهٔ «فایل‌ها» در UI (Preact):** فقط از `/files/*` روی شاهراه استفاده می‌کند؛ هیچ کد Kotlin ندارد.
4. **Kotlin فقط برای کارهای سیستمی‌ای که JS/WASM نمی‌توانند:** انتخاب پوشه/فایل بیرونی با SAF (`ACTION_OPEN_DOCUMENT_TREE`/`ACTION_OPEN_DOCUMENT`) و دادن grant موقت به‌عنوان یک root به موتور، به‌اشتراک‌گذاری/باز کردن با سایر اپ‌ها، ذخیره در Downloads با MediaStore و انتخابگر تصویر برای آپلود. این پل نازک (`android.fs.pick`/`android.fs.share`/`android.fs.export`) است، نه مدیر فایل؛ هیچ منطق دامنه/فهرست/جست‌وجو در Kotlin نیست.
5. **چرا Kotlin نه:** اگر منطق فایل در Kotlin باشد، پلاگین WASM/ایجنت بدون JNI→Kotlin→Rust نمی‌تواند از آن استفاده کند؛ شاهراه واحد می‌شکند، تست‌پذیر نیست، فقط اندروید است و با بسته‌های کاتالوگ آپدیت نمی‌شود. Kotlin قفل‌شده در APK است و اصل ویرایش‌پذیری ایجنت را نقض می‌کند.
6. **وضعیت فعلی کد (پایان فاز ۲۰):** پلاگین WASM `plugins/tool-fs` همهٔ ابزارهای `fs.list/read/content/stat/write/edit/search/mkdir/move/copy/delete/export/import` را دارد و host function `fs` در موتور آن‌ها را به `crates/host/src/workspace.rs` می‌سپارد؛ ریشهٔ workspace روی دسکتاپ/سرور کنار دایرکتوری داده و روی اندروید `filesDir/workspace` است. `filesDir/ui` برای ویرایش UI توسط ایجنت همچنان از ابزارهای `ui.*` (فاز ۱۵) و scope `ui` استفاده می‌کند، نه `tool-fs` آزاد. SAF برای انتخاب پوشهٔ بیرونی هنوز پیاده نشده است (اختیاری). **تست‌های این فاز نوشته شده‌اند اما اجرا نشده‌اند.**
7. **خروجی به `/sdcard/Download`:** در UI دکمهٔ «ذخیره در Downloads» → `POST /files/export` روی شاهراه (فقط با اقدام/تأیید کاربر) → host function `fs.export` در موتور native → JNI upcall به `AndroidBridge.exportToDownloads(name, mime, bytes)`. اندروید ۱۰+ (API 29+) با `MediaStore.Downloads` در `Download/rustaishop/` می‌نویسد (بدون مجوز حافظه)؛ اندروید ۹ و پایین‌تر با `WRITE_EXTERNAL_STORAGE`؛ اختیاری: SAF `OPEN_DOCUMENT_TREE` برای انتخاب پوشهٔ دلخواه. `MANAGE_EXTERNAL_STORAGE` استفاده نمی‌شود.
8. **فایل از محیط هارنس چطور به گوشی می‌رسد:** اگر هارنس/ایجنت روی گوشی است، فایل همان‌جا در `filesDir/workspace` است و مستقیم export می‌شود؛ اگر هارنس روی سرور/دسکتاپ جداست، فایل را از طریق HTTPS (API/آرتیفکت هارنس) در دسترس بگذار و در اپ با `POST /files/import` (دانلود با host function `http` و allowlist) وارد workspace کن، بعد export کن؛ یا در توسعه از `adb push` روی کامپیوتر متصل استفاده کن.

## ۴. مراحل

| فاز | کار | معیار پذیرش |
|---|---|---|
| ۰ | Scaffold: workspace، `kernel` با رجیستری سرویس/پلاگین + تست‌های واحد، `host` که یک manifest داخلی را ثبت می‌کند، CI | CI سبز؛ `cargo test -p kernel` |
| ۱ | `kernel` نهایی: نسخه‌بندی، حل وابستگی، capability، رویدادهای چرخهٔ عمر، تست معماری | هیچ وابستگی سنگین در kernel؛ تست حل تعارض نسخه |
| ۲ | 🔶 `host`: loader، manifest (TOML)، نصب از پوشه/URL، enable/disable، rollback، لاگ؛ مدیریت زمان اجرا از پل HTTP و سرویس `plugin` (نصب/حذف/فعال/غیرفعال/reload، جداسازی بستهٔ خراب، بوت با صفر پلاگین) | نصب/حذف/تغییر وضعیت یک پلاگین بدون بیلد host و بدون ری‌استارت؛ تأیید end-to-end روی دستگاه/APK در انتظار CI |
| ۳ | ✅ `runtime-wasm` (extism) + host functionهای لاگ، kv، http محدود + پلاگین نمونه `hello` | پلاگین WASM اجرا و تست می‌شود |
| ۴ | ✅ `runtime-native`: مدیریت sidecar با manifest امضاشده | یک sidecar آزمایشی نصب/اجرا/توقف |
| ۵ | ✅ `config` + `storage-sqlite` + trait `Secrets` (اتصال Keystore در فاز ۶ با `host-android`) | دادهٔ ماندگار و کلید امن |
| ۶ | 🔶 `model-openai` + `agent` + پل سرویس و دستور `call` انجام شد؛ `host-android` (JNI + Keystore cdylib) ساخته شد؛ اجرای نوبت واقعی روی دستگاه مانده | روی شبیه‌ساز/دستگاه، پاسخ واقعی مدل |
| ۷ | `tool-fs`، `tool-shell`، `tool-logs`، `tool-system` | هر ابزار یک پلاگین مستقل؛ نصب/حذف بدون بیلد |
| ۸ | 🔶 `mcp` (پلاگین WASM: `mcp.connect` / `mcp.tools.list` / `mcp.tools.call` روی Streamable HTTP) | کد، تست‌ها و CI سبز است؛ اتصال به یک سرور MCP واقعی و فراخوانی ابزار باقی مانده |
| ۹ | ✅ **`store-woo` به‌صورت پلاگین (مختومه):** کلاینت REST `wc/v3`، ابزارهای محصول/سفارش/موجودی/دسته‌بندی، اعتبارنامه از secrets، پل HTTP (`host::serve`)، گیت تأیید دو مرحله‌ای برای نوشتن، و حل چالش ضدربات AES — همگی انجام و روی فروشگاه واقعی `rustshop.kesug.com` تأیید شدند. ابزارهای مشتری/کوپن/گزارش به فاز بعد منتقل شدند (لازم نیستند) | ✅ خواندن و نوشتن تأییدشده روی فروشگاه واقعی از مسیر پل HTTP؛ حذف پلاگین اپ منوط به فاز UI کاتلین |
| ۱۰ | `zenproxy` (بازنویسی WASM در Rust؛ nodejs-mobile حذف شد) | zenproxy داخل اپ بالا بیاید و `/health` جواب دهد |
| ۱۱ | — (Aether به **فاز پایانی ۲۱** منتقل شد؛ این شماره فعلاً بدون کار است تا شماره‌گذاری فازهای قبلی نشکند) | — |
| ۱۲ | `gateway-telegram` | پیام از تلگرام به ایجنت برسد |
| ۱۳ | `apps/server` | همان هسته روی VPS اوبونتو |

### فازهای نسل ۲ (۱۴ تا ۲۱) — با جزئیات

> در هر فاز، بند «ویرایش‌پذیری ایجنت» شرط پذیرش دارد: هر چیزی که در آن فاز
> قابل‌تغییر می‌شود باید از ابزارهای ایجنت خواندنی، نوشتنی، اعمال‌شدنی و
> برگشت‌پذیر باشد. مرز ثابت (موتور native/APK و مقادیر خام رازها) در بخش ۳٫۵
> تعریف شده است.

#### فاز ۱۴ — UI روی دیسک (WebView + Preact/htm) و کاتالوگ v2 پایه

**هدف:** حذف UI کامپایل‌شده از APK و جایگزینی با بستهٔ `ui` روی دیسک که بدون بیلد و با reload WebView اعمال می‌شود.

**کارها:**
1. `apps/android-kotlin`: حذف صفحه‌های Compose (`ui/**`) و وابستگی‌های Compose/Kotlin UI از Gradle؛ نگه‌داشتن یک `MainActivity` با `WebView`، `NativeBackend` (شروع/توقف موتور) و `AndroidBridge` باریک با `token()`، `uiReady(version)`، `reload()`، `secrets`/Keystore و `boot.*`. صفحهٔ سادهٔ `boot.html` داخل APK برای نصب اولیه/تعمیر. هیچ API دامنه‌ای از JNI عبور نمی‌کند.
2. `crates/host/src/serve.rs` (شاهراه واحد): افزودن سرو استاتیک `GET /ui/*` از `<filesDir>/ui` (با جلوگیری از path traversal) و هدایت `/` به `/ui/index.html`؛ WebView روی `http://127.0.0.1:8080/ui/index.html` لود می‌شود و توکن را از `android.token()` می‌گیرد (CSP سخت‌گیرانه، `connect-src` فقط self/loopback). همهٔ APIها، ابزارها و routeهای پلاگین‌ها فقط از همین روتر عبور می‌کنند و Kotlin هیچ مسیر داده‌ای موازی ندارد.
3. پوشهٔ `ui/` در ریپو: `index.html`، `app.js` (Preact + htm)، `style.css`، `theme.json`، `vendor/preact.module.js`، `vendor/preact-hooks.module.js`، `vendor/htm.module.js` (همه نسخه‌دار در گیت؛ Node/Vite لازم نیست). حداقل صفحه‌ها: فروشگاه/پلاگین‌ها/چت/تنظیمات، معادل قابلیت‌های فعلی؛ همه با `fetch` به API محلی.
4. `scripts/plugin-catalog.py`: گزینهٔ `--ui-dir ui` برای ساخت `ui.zip` و تولید `catalog-v2.json` با `schema:2` و `packages` شامل `kind:"ui"` (id=`ui`) و `kind:"plugin"`؛ در کنار `catalog.json` v1 فعلی (سازگاری با اپ قدیمی تا حذف کامل آن).
5. بوت‌استرپ اولیه: اگر `<filesDir>/ui/index.html` نبود، موتور native کاتالوگ v2 را می‌خواند، `ui.zip` را دانلود و با بررسی `sha256` در `filesDir/ui` باز می‌کند، سپس WebView را به UI می‌برد. در نبود شبکه، `boot.html` پیام خطا و دکمهٔ تلاش مجدد نشان می‌دهد.
6. حذف `ApiClient.kt` در صورت بی‌استفاده‌شدن؛ به‌روزرسانی CI (job کاتلین فقط پوسته را می‌سازد؛ تست‌های لازم به Rust/HTTP یا تست سادهٔ JS منتقل می‌شوند).

**ویرایش‌پذیری ایجنت (پایان فاز):** فایل‌های `filesDir/ui/**` روی دیسک خواندنی/نوشتنی‌اند؛ ویرایش `style.css`/`app.js`/`theme.json` + reload باید تغییر را نشان دهد. تا فاز ۱۵ این کار از طریق `tool-fs` با scope محدود به `filesDir/ui` انجام می‌شود.

**معیار پذیرش:**
- APK دیگر هیچ صفحهٔ Compose و هیچ `assets/plugins` ندارد؛ حجم APK کاهش یابد.
- نصب تازه → `boot.html` → دریافت کاتالوگ v2 → نصب `ui.zip` → UI Preact بالا می‌آید و `/health` و `/plugins` را صدا می‌زند.
- ویرایش دستی یک فایل UI روی دیسک + reload → تغییر دیده می‌شود.
- CI سبز: بیلد پوستهٔ باریک + تست‌های Rust + ساخت `ui.zip` و `catalog-v2.json`.

#### فاز ۱۵ — ابزار ویرایش UI برای ایجنت + reload و برگشت خودکار

**هدف:** ایجنت داخل اپ بتواند UI را بخواند، ویرایش کند، اعمال کند و در صورت خرابی خودکار برگردد؛ تغییر با reload WebView اعمال شود.

**کارها:**
1. پلاگین WASM `plugins/ui` با capability `ui` و سرویس `ui`؛ ابزارها: `ui.list`، `ui.read`، `ui.write` (فقط در `filesDir/ui/candidate/`)، `ui.apply`، `ui.rollback`، `ui.status`، و اختیاری `ui.screenshot`.
2. `ui.apply`: اعتبارسنجی فایل‌های ضروری (`index.html`، `app.js`)، جابه‌جایی اتمیک `current→previous` و `candidate→current`، افزایش `filesDir/ui/version`، فراخوانی host function `ui.reload` برای reload کردن WebView.
3. `AndroidBridge.uiReady(version)`: UI پس از اولین رندر آن را صدا می‌زند؛ اگر ظرف ۵ ثانیه نیامد، پوسته `previous` را برمی‌گرداند، reload می‌کند و پیام خطا نشان می‌دهد.
4. تأیید: `ui.apply` و `ui.rollback` از گیت تأیید دو مرحله‌ای موجود استفاده می‌کنند؛ `ui.write` روی `candidate` آزاد است؛ scope `fs` پلاگین‌ها به `filesDir/ui` محدود می‌شود.
5. routeهای دیباگ روی روتر برای تست: `GET /ui/status` (نسخهٔ فعلی/قبلی/وضعیت) و `POST /ui/reload` (برای تست‌های CI/دسکتاپ).

**ویرایش‌پذیری ایجنت (پایان فاز):** هر فایل UI شامل HTML/CSS/JS/theme.json از طریق ابزارهای `ui.*` قابل خواندن، ویرایش، اعمال و برگشت است؛ ایجنت می‌تواند یک صفحه یا کل CSS را عوض کند و نتیجه را بعد از reload ببیند.

**معیار پذیرش (تست end-to-end روی دستگاه/شبیه‌ساز):**
- به ایجنت «رنگ دکمه‌ها را آبی کن» می‌گوییم → `style.css` را در `candidate` می‌نویسد → با تأیید `ui.apply` → پس از reload تغییر دیده می‌شود.
- نوشتن عمدی JS خراب → `uiReady` نمی‌آید → برگشت خودکار به `previous` و بالا آمدن UI سالم + گزارش خطا.
- حذف/خاموش‌کردن پلاگین `ui` → UI سالم می‌ماند و فقط امکان ویرایش UI توسط ایجنت از دست می‌رود.

#### فاز ۱۶ — مغز قابل‌آپدیت (`core.wasm`) و wasmtime مستقیم

**هدف:** انتقال `kernel` + مدیر پلاگین + روتر HTTP به بستهٔ `core` و کاهش موتور native به wasmtime + host functionها + JNI؛ آپدیت مغز بدون APK با A/B و برگشت خودکار.

**کارها:**
1. crate جدید `crates/core` (هدف `wasm32-wasip1`): انتقال `kernel` (به‌صورت کتابخانه)، مدیر پلاگین/loader، `serve.rs` (روتر HTTP + routeهای `/plugins`/`/ui`/...)، و سرویس مدیر پلاگین از `crates/host` به core. تابع صادرشدهٔ `handle_http(method, path, headers, body)` + پاسخ استریمی/SSE.
2. موتور native (`host` و `host-android`): جایگزینی extism با `wasmtime` مستقیم (Cranelift JIT یا ماژول precompile/AOT `Module::deserialize` برای arm64 در CI)؛ host functionهای پایه: `http` client با allowlist، `storage`/`kv`، `fs` scoped، `secrets`، `log`، `clock`، `ui.reload`؛ `process` فقط هدف سرور/دسکتاپ. listener و پارس HTTP در native می‌ماند و درخواست‌ها را به `handle_http` در core می‌دهد.
3. بوت core: `filesDir/core/current/core.wasm` از کاتالوگ v2 (`kind:"core"`، id=`core`)؛ دو slot A/B؛ health با `GET /live` (از طریق `handle_http`)؛ اگر core جدید ظرف ۵ ثانیه جواب نداد → برگشت به `previous` و ثبت لاگ؛ اگر هیچ core سالمی نبود → `boot.html` با دکمهٔ «تعمیر/دانلود core».
4. `scripts/plugin-catalog.py`: ساخت `core.zip` (ریشه: `core.toml` + `core.wasm`) با `sha256` و مدخل `kind:"core"` در کاتالوگ v2.
5. حذف وابستگی extism از مسیر Android/core (و در صورت امکان از پلاگین‌ها با حفظ ABI فعلی `plugin_sdk`)؛ تست‌های router/plugin-admin روی core (wasm) اجرا شوند.
6. `crates/host/src/sidecar.rs`: فقط برای اهداف غیراندرویدی کامپایل/استفاده شود؛ کاتالوگ اندروید فقط `runtime=wasm` می‌پذیرد.

**ویرایش‌پذیری ایجنت (پایان فاز):** بستهٔ `core` از کانال dev/stable قابل نصب/برگشت است و ایجنت (از طریق مدیر بسته با تأیید) می‌تواند کد core را در ریپو ویرایش، تست، از CI منتشر و روی دستگاه نصب/برگشت دهد. سرویس `plugin`/`package` ابزارهای لازم را در اختیار ایجنت می‌گذارد.

**معیار پذیرش:**
- اپ با `core.wasm` از دیسک بالا می‌آید؛ APK فقط موتور native + پوستهٔ WebView + `boot.html` دارد.
- آپدیت core از کانال dev بدون APK اعمال می‌شود؛ core خراب عمدی → برگشت خودکار به `previous`.
- تست‌های موجود روتر/مدیریت پلاگین روی core سبزند و `kernel` همچنان فقط رجیستری است (تست معماری CI).
- مسیر Android دیگر از extism استفاده نمی‌کند؛ CI سبز.

#### فاز ۱۷ — کاتالوگ v2 کامل، کانال‌های stable/dev و نصب تمیز

**هدف:** همهٔ بسته‌ها (`core`/`ui`/`plugin`) از کاتالوگ v2 با کانال stable/dev نصب/آپدیت/برگشت شوند و نصب تازه با APK خام کامل شود.

**کارها:**
1. CI/اسکریپت: انتشار دو کانال (`stable` و `dev`) با `catalog.json` v2 (`schema:2`، `channel`، `packages` با `kind`/`version`/`sha256`/`size`/`url`/`roles`/`requires`)؛ بسته‌های `core.zip`، `ui.zip` و `<id>.zip` هر سه. (ریلیز/فایل v1 تا پایان مهاجرت دست‌نخورده بماند.)
2. مدیر بسته در core: `GET /packages` (وضعیت core/ui/plugin و نسخه/کانال)، `POST /packages/{id}/install|rollback|channel`، کاتالوگ URL قابل تنظیم در `config`/تنظیمات (پیش‌فرض stable).
3. UI صفحهٔ «بسته‌ها»: نمایش core/ui/plugin با نسخه، کانال، وضعیت (`loaded/disabled/failed/installed`) و دکمه‌های نصب/آپدیت/برگشت.
4. گیت تأیید: آپدیت/جایگزینی `core` و `ui` و حذف پلاگین نیازمند تأیید کاربر؛ نصب پلاگین معمولی طبق سیاست قبلی. **(توسط فاز ۱۹ supersede شد: نصب/آپدیت/حذف/فعال‌سازی/غیرفعال‌سازی/reload/rollback همهٔ پلاگین‌ها و بسته‌ها اکنون از `package.*` گیت تأیید عبور می‌کنند.)**
5. تست نصب تمیز: پاک‌کردن کامل داده/فایل‌های اپ → بوت → `boot.html` → کاتالوگ stable → نصب `core` → `ui` → پلاگین‌ها (انتخاب/پیش‌فرض‌ها) → اپ کامل کار کند.

**ویرایش‌پذیری ایجنت (پایان فاز):** ایجنت می‌تواند کانال را عوض کند (stable↔dev)، `catalog URL` را تغییر دهد، هر بسته‌ای را نصب/آپدیت/برگشت دهد و یک بستهٔ canary را تست و سپس rollback کند — همه بدون APK.

**معیار پذیرش:**
- روی گوشی با APK خام: core/ui/pluginها از کاتالوگ v2 می‌آیند و اپ بالا می‌آید.
- تغییر کانال به dev، نصب نسخهٔ canary (مثلاً core یا ui)، دیدن تغییر، برگشت به stable با rollback.
- کاتالوگ v2 از لینک عمومی بدون احراز هویت قابل دریافت است و هر مدخل `sha256` دارد.

#### فاز ۱۸ — storage در موتور native و جمع‌بندی sidecarها

**هدف:** SQLite به‌عنوان قابلیت پایهٔ موتور native؛ حذف sidecar قابل‌دانلود از مسیر اندروید. (Aether به فاز پایانی ۲۱ منتقل شده است.)

**وضعیت:** پیاده‌سازی کد انجام شده است — `storage-sqlite` به‌صورت کتابخانهٔ native
در host لینک می‌شود، `host_storage` در موتور WASM هست، ابزارهای `storage.*`
از شاهراه با گیت تأیید نوشتن در دسترس‌اند، مهاجرت یک‌بارهٔ `storage.json` و
`storage.sqlite` انجام می‌شود و کاتالوگ/CI اندروید فقط WASM می‌فرستد. تست‌های
CI/دستگاه و ماتریس کامل تأیید در فاز ۱۹ نهایی می‌شوند.

**کارها:**
1. افزودن `storage` به host functionهای موتور native با `rusqlite` (bundled) روی `<data_dir>/shop.db` (`filesDir/data/shop.db` روی اندروید)؛ host function `host_storage` با عملیات `get/put/list/delete` روی KV؛ پلاگین‌ها با capability `storage`/`kv` (هم‌ارز)؛ ابزارهای میزبان `storage.get|list|put|delete` و `storage.tools.list`؛ مهاجرت یک‌بارهٔ داده‌های `storage.json` و `storage.sqlite` قدیمی بدون بازنویسی مقادیر تازه‌تر.
2. حذف `storage-sqlite`/`storage-sidecar` از بسته‌ها و مسیر اجرای اندروید؛ runtime sidecar فقط برای `apps/server`/دسکتاپ می‌ماند و بستهٔ `[sidecar]` در مسیر نصب سرور/router رد می‌شود؛ capability `process` روی اندروید در موتور رد می‌شود.
3. اطمینان از اینکه همهٔ پلاگین‌های اندرویدی (zenproxy، store-woo، ابزارها، ...) فقط WASM و از کاتالوگ‌اند؛ اسکریپت کاتالوگ پلاگین‌های `[sidecar]` را skip می‌کند و `runtime` همهٔ مدخل‌ها `wasm` است.

**ویرایش‌پذیری ایجنت (پایان فاز):** ایجنت می‌تواند کد پلاگین‌های storage را در ریپو ویرایش و از کانال dev نصب/برگشت کند؛ داده‌های `shop.db` را از طریق ابزار `storage.*` (با تأیید برای نوشتن/حذف) بخواند/تغییر دهد؛ در محیط توسعه/سرور sidecarها را هم ویرایش و تست کند.

**معیار پذیرش:**
- پلاگین WASM بدون پروسهٔ جدا به SQLite دسترسی دارد و تست‌های persistence پاس می‌شوند.
- هیچ sidecar/باینری native دانلودی در مسیر اندروید نصب یا اجرا نمی‌شود؛ کاتالوگ اندروید فقط `core`/`ui`/پلاگین WASM دارد.

#### فاز ۱۹ — امنیت، عیب‌یابی، تست end-to-end و تحویل

**هدف:** تثبیت همهٔ فازهای قبل: ایجنت همه‌جا را ویرایش و عیب‌یابی می‌کند، خرابی‌ها خودکار برمی‌گردند، APK فقط پوسته/موتور است و مستندات کامل‌اند.

**وضعیت:** پیاده‌سازی کد انجام شده است — گیت تأیید برای نوشتن‌های حساس و مدیریت پلاگین/بسته‌ها در HTTP اعمال شده، پل سرویس fail-closed است، `plugin.invoke` فقط‌خواندنی است، `plugin.rollback` ساخته شده، `logs.read`/`GET /logs` فعال است، UI عملیات تأیید را می‌پرسد، APK audit در CI اضافه شده و سه سناریوی e2e در `crates/host/src/serve.rs` نوشته شده‌اند. **تست‌ها/CI/دستگاه توسط عامل این تغییرات اجرا نشده‌اند** (فقط `rustfmt --check` و بررسی YAML/متن)؛ `ui.screenshot` پیاده‌سازی نشده (اختیاری/به تعویق افتاده).

**کارها:**
1. اعمال ماتریس مجوز/تأیید بخش ۳٫۵: خواندن آزاد (به‌جز مقادیر خام رازها)، نوشتن حساس (core/ui/حذف پلاگین/storage) با تأیید دو مرحله‌ای، auto-rollback. **انجام شد:** storage write، `ui.apply/rollback`، همهٔ `plugin.install/uninstall/enable/disable/reload/rollback`، `package.core|ui|plugin.install`، `package.core|ui|plugin.rollback` و `package.channel`/`package.catalog` پشت `approval_gate` هستند؛ rollback خودکار UI با watchdog ۵ ثانیه‌ای `uiReady` و rollback خودکار core با boot probe `/live` موجود است.
2. ابزارهای عیب‌یابی ایجنت: `logs.read` (سرویس tool-logs / `GET /logs`)، `plugin.invoke` برای تست مستقیم ابزار/route، نصب dev از `base64`/`dir`، `ui.screenshot` اختیاری، تونل دیباگ مستند (`adb forward` یا تونل احراز هویت‌شده). **انجام شد:** `logs.read`/`GET /logs`، `plugin.invoke` فقط‌خواندنی (نوشتن‌ها و routeهای مدیریتی رد می‌شوند)، نصب dev از `archive_base64`/`dir`، و مستند تونل دیباگ در `README-fa.md`؛ `ui.screenshot` پیاده‌سازی نشد (اختیاری).
3. تست‌های end-to-end در CI/دستگاه: نصب تمیز؛ ویرایش UI توسط ایجنت + apply + reload + rollback؛ آپدیت core خراب + برگشت؛ نصب پلاگین خراب + دیدن `failed` + حذف/برگشت. **انجام شد:** سه سناریوی e2e در `crates/host/src/serve.rs` با نام‌های `agent_ui_edit_apply_reload_and_rollback_end_to_end`، `a_staged_broken_core_update_boots_the_previous_core` و `broken_plugin_install_is_reported_failed_and_rolls_back_or_is_removed`؛ تست UI فقط وقتی `ui.wasm` در CI ساخته شود اجرا می‌شود (فایل محلی فعلاً موجود نیست). نصب تمیز با تست‌های bootstrap/core_store و smoke CI پوشش داده می‌شود؛ تست e2e جداگانه برای نصب تمیز اضافه نشد.
4. به‌روزرسانی `README-fa.md`، `docs/ARCHITECTURE-fa.md` و همین `ROADMAP-fa.md`؛ حذف اشاره‌های قدیمی به Compose/extism/sidecar در اندروید. **انجام شد** (به‌همراه `apps/android-kotlin/README-fa.md`).
5. بازبینی APK: نبود هرگونه plugin/ui/core/کد دامنه در آن؛ فقط WebView shell + موتور native + `boot.html` (باینری ثابت Aether در فاز پایانی ۲۱ اضافه می‌شود). **انجام شد:** دو step در CI به نام‌های «Audit the Android shell» و «Audit APK contents» اضافه شد که فقط `assets/boot.html`، چهار فایل Kotlin، و کتابخانه‌های `libhost_android.so`/`libc++_shared.so` را می‌پذیرند و هر `.wasm/.zip/.toml` یا پوشهٔ `assets/plugins|ui|core` را رد می‌کنند.

**ویرایش‌پذیری ایجنت (پایان فاز):** همهٔ موارد فازهای ۱۴–۲۰ از ابزارهای ایجنت قابل خواندن، ویرایش، اعمال و برگشت‌اند؛ تنها مرزهای ثابت، موتور native/APK و مقادیر خام رازها هستند.

**معیار پذیرش:**
- هر سه سناریوی تست end-to-end موفق باشند.
- APK نهایی حداقلی باشد و هیچ کد قابل‌ویرایشی داخلش نباشد.
- مستندات کامل و CI سبز باشد.

> این معیارها با اجرای CI واقعی تأیید می‌شوند؛ عامل تغییرات فقط بررسی سبک/فرمت محلی انجام داده و CI/دستگاه را اجرا نکرده است.

#### فاز ۲۰ — مدیریت فایل در اپ و خروجی به `/sdcard/Download`

**هدف:** صفحهٔ «فایل‌ها» در UI + ابزارهای ایجنت + خروجی امن به Download گوشی؛ همه از شاهراه HTTP و با پل نازک Kotlin برای MediaStore/SAF.

**وضعیت:** پیاده‌سازی کد انجام شده است — `plugins/tool-fs` کامل شد (۱۴ ابزار و routeهای `/files/*`)، `crates/host/src/workspace.rs` با canonicalize/رد symlink و نوشتن اتمیک اضافه شد، صفحهٔ «فایل‌ها» فقط با `fetch("/files/*")` ساخته شد، و `fs.export` از JNI به `AndroidBridge.exportToDownloads` می‌رسد (API 29+ با `MediaStore.Downloads` و API ≤28 با `WRITE_EXTERNAL_STORAGE`). **تست‌ها/CI/دستگاه اجرا نشده‌اند و تست واقعی export روی API 29+/28 نیازمند دستگاه/امولاتور است**؛ SAF برای انتخاب پوشهٔ دلخواه پیاده نشده (اختیاری).

**کارها:**
1. تکمیل پلاگین WASM `plugins/tool-fs`: ابزارهای `fs.list/read/write/edit/search/mkdir/move/copy/delete/stat` روی host function `fs` با scope؛ routeهای `/files/*` روی شاهراه: `GET /files` (فهرست)، `GET /files/content`، `PUT /files/content`، `POST /files/upload`، `POST /files/mkdir|move|copy|import`، `DELETE /files`، `POST /files/export`. نوشتن/حذف/export با تأیید و لاگ.
2. صفحهٔ «فایل‌ها» در `ui/`: مرور پوشه‌ها، پیش‌نمایش/ویرایش متن، آپلود/دانلود، جست‌وجو، دکمهٔ «ذخیره در Downloads» برای فایل انتخاب‌شده؛ فقط `fetch` به `/files/*`، بدون کد Kotlin.
3. پل خروجی اندروید: host function `fs.export` (با capability و اقدام صریح کاربر) → JNI upcall به `AndroidBridge.exportToDownloads(name, mime, bytes)`:
   - API 29+: `MediaStore.Downloads` با `RELATIVE_PATH = Download/rustaishop/` (بدون مجوز حافظه، بدون `MANAGE_EXTERNAL_STORAGE`)؛
   - API ≤28: نوشتن در `Environment.DIRECTORY_DOWNLOADS` با مجوز `WRITE_EXTERNAL_STORAGE`؛
   - اختیاری: SAF `OPEN_DOCUMENT_TREE` برای انتخاب پوشهٔ دلخواه کاربر (grant پایدار).
   - نام فایل sanitize شود؛ پیام موفقیت/خطا به UI برگردد و در لاگ ثبت شود.
4. ورود فایل از هارنس: هارنس روی گوشی → فایل در `filesDir/workspace` و مستقیم export؛ هارنس روی سرور/دسکتاپ → فایل با HTTPS در دسترس، `POST /files/import` با allowlist آن را وارد workspace می‌کند، سپس export؛ یا در توسعه `adb push` از کامپیوتر به `/sdcard/Download/`.
5. تست‌ها: export روی API 29+ و 28، رد مسیرهای غیرمجاز، رد export بدون تأیید، عدم استفاده از `MANAGE_EXTERNAL_STORAGE`.

**ویرایش‌پذیری ایجنت (پایان فاز):** ابزارها و routeهای `/files/*` از پلاگین `tool-fs` قابل خواندن/نوشتن/حذف/جست‌وجو و export هستند؛ صفحهٔ فایل‌ها بخشی از `ui/` است و با `ui.*` ویرایش می‌شود؛ پل Kotlin فقط MediaStore/SAF را انجام می‌دهد و منطق فایل ندارد.

**معیار پذیرش:**
- در اپ یک فایل از workspace انتخاب می‌شود و با دکمهٔ «ذخیره در Downloads» در `/sdcard/Download/rustaishop/` (نمایش در Files) دیده می‌شود.
- ایجنت می‌تواند فایل را در workspace بسازد/ویرایش کند و UI آن را ببیند و export کند؛ فایل خراب/غیرمجاز رد می‌شود.
- `tool-fs` از کاتالوگ آپدیت می‌شود و اضافه‌کردن ابزار فایل جدید نیاز به APK ندارد.

> این معیارها با اجرای CI/دستگاه واقعی تأیید می‌شوند؛ عامل تغییرات فقط بررسی‌های سبک/فرمت محلی و بازبینی کد/ایستا انجام داده و تست‌های Cargo، CI و Android را اجرا نکرده است.

#### فاز ۲۱ (پایانی) — Aether: تونل WARP کاربر‑فضایی و شبکهٔ واحد هارنس

**پیش‌نیاز:** فازهای ۱۴ تا ۲۰ کامل شده باشند. این فاز آخرین فاز است و باینری ثابت Aether را به APK نهایی اضافه می‌کند.

**هدف:** همهٔ ترافیک خارجی هارنس (مدل، ووکامرس، MCP، ابزار HTTP، zenproxy، آپدیت بسته‌ها) از Aether عبور کند؛ Aether بدون TUN/root و به‌صورت userspace WARP کار کند؛ config از فایل قابل ویرایش باشد و در نبود Aether خروجی fail-closed شود.

**کارها:**
1. افزودن باینری arm64 رسمی Aether به APK در `lib/arm64-v8a/aether` (بیلد قابل‌تکرار/هش‌دار)؛ فقط همین باینری ثابت Aether به APK اضافه می‌شود. به‌روزرسانی خود باینری = APK جدید.
2. supervisor در موتور native (نه Kotlin): `start/stop/restart/status/health/logs`، auto-start اختیاری، دایرکتوری داده/هویت `filesDir/aether/data` با دسترسی خصوصی، لاگ محدود، خواندن config از `filesDir/aether/aether.conf` (TOML/JSON) و ساخت args؛ کلیدها: `protocol`, `carrier`, `scan_mode`, `family`, `noize`, `extra_args`, `socks_port`, `http_port`, `shim_port`, `require_aether`, `allow_direct_bootstrap`, `upstream_url`.
3. الزام host function `http` (تنها مسیر خروج شبکهٔ core/پلاگین‌ها) به پروکسی Aether (SOCKS5/HTTP CONNECT)؛ DNS از طریق پروکسی؛ استثنای فقط loopback UI↔core/پروکسی؛ هیچ پلاگینی سوکت خام ندارد؛ env پروکسی برای پروسه‌های فرزند سرور/دسکتاپ (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` و `NO_PROXY`).
4. Fail-closed: با `require_aether=true` (پیش‌فرض)، نبود/خرابی Aether باعث رد ساختاریافتهٔ هر درخواست خارجی شود، نه اتصال مستقیم. UI/loopback و `boot.html` سالم بمانند. مسیر مستقیم فقط اتصال خود Aether به گیت‌وی WARP و (در صورت اجازهٔ صریح `allow_direct_bootstrap`) دانلود بسته‌های ترمیم.
5. API کنترل `/aether/api` (`GET` وضعیت و `POST` actionهای `start/stop/restart/shim-start/shim-stop/status`) روی شاهراه واحد؛ صفحهٔ تنظیمات Aether در UI (Preact)؛ ابزارهای ایجنت `aether.status/start/stop/restart/config.get/config.set`؛ ویرایش config از روی دیسک با `tool-fs`/UI و اعمال با restart (بدون APK).
6. روی سرور/دسکتاپ: اجرای Aether به‌صورت sidecar معمولی (نصب/حذف از کاتالوگ/URL با manifest امضاشده) یا با همان supervisor، اختیاری.
7. تست‌ها: تست عبور ترافیک مدل/ووکامرس/ابزار HTTP از تونل (وضعیت/لاگ)؛ تست fail-closed با خاموش‌کردن Aether؛ تست تغییر config بدون APK؛ تست نبود نشت DNS/خروج مستقیم.

**ویرایش‌پذیری ایجنت (پایان فاز):** config/UI و کنترل start/stop/restart Aether از ابزارهای ایجنت قابل خواندن/ویرایش/اعمال/برگشت‌اند؛ تنها مرز ثابت، خود باینری Aether داخل APK (و موتور native/APK) و مقادیر خام رازهاست.

**معیار پذیرش:**
- با روشن‌بودن Aether، ترافیک خارجی مدل/ووکامرس/ابزار HTTP از تونل عبور کند و در لاگ/وضعیت تأیید شود.
- با خاموش‌شدن Aether و `require_aether=true` هیچ درخواست خارجی مستقیم نرود و UI/loopback سالم بماند.
- config از فایل/UI تغییر کند و بدون APK اعمال شود؛ APK نهایی فقط یک باینری ثابت Aether اضافه داشته باشد.
- مستندات به‌روز و CI سبز باشد.

## ۵. مدل امنیت

- پلاگین‌ها WASM سندباکس‌شده با capability صریح: `log`, `kv`, `storage`, `http(hosts)`, `fs(scope)`, `ui(scope)`, `secrets`, `process(spawn با تأیید؛ فقط سرور/دسکتاپ)`.
- **اصل «ایجنت همه‌جا را می‌بیند و ویرایش می‌کند»:** خواندن همهٔ کد و فایل‌های مجاز در scope مجاز است (به‌جز مقادیر خام رازها)؛ نوشتن در مسیرهایی که `fs`/`ui`/`storage` داده شده مجاز است و عملیات حساس (apply UI، آپدیت core/ui، حذف پلاگین، نوشتن/حذف storage) با تأیید دو مرحله‌ای کاربر انجام می‌شود. ابزار `tool-fs` برای خواندن مجوز نمی‌خواهد (جز محدودهٔ ریشه) و برای هر تغییر `fs` را بررسی می‌کند؛ در غیر این صورت خطای مجوز می‌دهد، نه سکوت. ماتریس کامل در بخش ۳٫۵.
- **یک شاهراه HTTP:** همهٔ APIها و ارتباط UI/ایجنت فقط از listener لوپ‌بک (`127.0.0.1:8080`) و با Bearer token رد می‌شوند؛ JNI فقط کنترل باریک موتور/WebView و Keystore را انجام می‌دهد. جزئیات در «شاهراه واحد HTTP و مرز JNI» (بخش ۳٫۵).
- **شبکهٔ خروجی فقط از Aether:** هیچ پلاگین یا کد core سوکت خام ندارد؛ هر ترافیک خارجی از host function `http` و پروکسی محلی Aether (SOCKS5/HTTP CONNECT) عبور می‌کند. فقط `localhost` برای UI↔core/پروکسی مستثناست. با `require_aether=true` و نبود/خرابی Aether درخواست‌های خارجی fail-closed رد می‌شوند و DNS از طریق پروکسی حل می‌شود. جزئیات در بخش «aether: تونل کاربر‑فضایی WARP و شبکهٔ واحد هارنس».
- **مدیریت sidecar:** پلاگین native/sidecar فقط در `apps/server`/دسکتاپ (خارج از مسیر اندروید) با manifest امضاشده و تأیید کاربر نصب/فعال/غیرفعال/حذف می‌شود. روی اندروید هیچ sidecar قابل‌دانلودی نصب، فعال یا اجرا نمی‌شود (W^X)؛ کاتالوگ اندروید فقط WASM می‌پذیرد و مدخل‌های sidecar در UI فیلتر/با پیام «روی این دستگاه پشتیبانی نمی‌شود» نشان داده می‌شوند. اگر باینری sidecar داخل APK ثابت باشد فقط enable/disable می‌شود و install/update/delete/حذف مستقل ندارد؛ بنابراین در معماری نسل ۲ sidecar روی اندروید نداریم. **استثنای طراحی‌شده:** باینری Aether (فاز پایانی ۲۱) به‌صورت ثابت داخل APK است، با config قابل ویرایش و supervisor در موتور native؛ این باینری با APK به‌روز می‌شود و sidecar قابل‌دانلود نیست.
- هر بستهٔ نصب‌شده از کاتالوگ v2 (core/ui/plugin) پیش از نصب `sha256` آن بررسی می‌شود؛ core/ui دو نسخهٔ A/B با health check و برگشت خودکار دارند.
- هسته هیچ کد پلاگینی را خودش اجرا نمی‌کند؛ تنها درِ ورود، host functionها هستند.
- مدل هرگز تأیید نمی‌دهد؛ تأیید به hash آرگومان‌ها گره خورده (همان اصل اپ فعلی).
- کلیدها فقط در Keystore اندروید (پوسته Kotlin)؛ هیچ کلیدی در Rust یا فایل‌های dep نماند. این شامل consumer key/secret ووکامرس هم می‌شود.
- هر پلاگین manifest نسخه/هش/امضا دارد؛ به‌روزرسانی فقط با تطبیق امضا.

## ۶. ریسک‌ها و کاهش

| ریسک | کاهش |
|---|---|
| wasmtime روی اندروید «کم‌آزمایش» است | فاز ۰/۳ روی CI واقعاً بیلد و اجرا شود؛ در نسل ۲ استفادهٔ مستقیم از wasmtime با precompile/AOT و تست CI؛ اگر شکست خورد، جایگزین: wasmer یا QuickJS-WASM |
| WebView + Preact از Compose کندتر/پرمصرف‌تر است | UI سبک و بدون کتابخانه‌های سنگین؛ اندازه‌گیری زمان استارت/حافظه در CI و دستگاه؛ عملیات شبکه غالب است |
| UI یا core خراب بعد از تغییر ایجنت/آپدیت | نسخهٔ قبلی (`previous`) + `uiReady`/health check + برگشت خودکار + `boot.html` برای تعمیر |
| نبود شبکه/کاتالوگ در نصب اولیه | `boot.html` با خطای روشن و تلاش مجدد؛ امکان نصب محلی dev (`dir`/`base64`) برای توسعه |
| رگرسیون مهاجرت Kotlin/Compose به WebView | انتقال صفحه‌ها یکی‌یکی با حفظ قرارداد HTTP؛ تست‌های Rust + e2e دستی؛ حذف Compose فقط بعد از پوشش کامل |
| ویرایش‌های ایجنت باعث خرابی یا سوءاستفاده شود | scope محدود `fs`/`ui`/`storage`، تأیید برای apply/core/ui/حذف، لاگ کامل تغییرات، برگشت خودکار |
| sidecar دانلودی روی اندروید کار نمی‌کند (W^X) | فقط WASM در کاتالوگ اندروید؛ SQLite به host function موتور native؛ Aether باینری ثابت داخل APK یا سرور |
| Aether روی شبکهٔ فیلترشده گیت‌وی پیدا نکند یا قطع شود | حالت‌های scan (`balanced/turbo/...`) و carrier h2/h3 قابل تنظیم در config؛ retry خودکار Aether؛ نمایش وضعیت/لاگ و دکمهٔ restart؛ fail-closed برای ترافیک هارنس تا نشت نکند |
| نشت ترافیک خارج از تونل Aether | `require_aether=true` پیش‌فرض؛ همهٔ خروجی فقط از host function `http` با پروکسی Aether؛ پلاگین‌ها سوکت خام ندارند؛ DNS از طریق پروکسی؛ تست egress در CI/دستگاه |
| کاتالوگ v2 با اپ قدیمی Kotlin سازگار نباشد | `catalog.json` نسخهٔ ۱ تا حذف کامل پوستهٔ Kotlin کنار v2 می‌ماند |
| بازنویسی zenproxy ممکن است از رفتار اصلی دور شود | تست قراردادی: همان شکل درخواست/پاسخ OpenAI-compatible؛ پذیرش فاز ۱۰ با `/health` |
| حجم APK | زمان‌اجرای Node بسته‌بندی نمی‌شود (nodejs-mobile حذف شد)؛ پلاگین WASM چند مگابایت است |
| JNI و دو زبان | مرز باریک: فقط `host-android` با چند تابع |
| Aether هویت/کلید WireGuard خود را نگه می‌دارد | فقط در حافظهٔ خصوصی اپ (`filesDir/aether/data` با دسترسی 0700)، خارج از backup/APK/git و لاگ‌ها؛ config حاوی راز نیست |
| هستهٔ «فقط رجیستری» نتواند کافی باشد | سرویس‌های سیستمی (runtime، config، storage) هم پلاگین‌اند؛ bootstrap حداقلی در host |
| ووکامرس با کلید نامعتبر یا فروشگاه آفلاین | خطای ساختاریافته، retry محدود، و ابزار باید کلید/آدرس را از تنظیمات بخواند؛ هیچ‌گاه کلید در لاگ نرود |

## ۷. معیار نهایی «موفق»

1. `kernel` فقط رجیستری باشد (تست معماری CI) و هیچ کلمه‌ای از دامنه در آن نباشد.
2. نصب/حذف/آپدیت هر بستهٔ زمان اجرا (`plugin`، `core`، `ui`) بدون بیلد APK.
3. با خاموش‌کردن پلاگین `agent`، اپ باز شود و رجیستری/ذخیره‌سازی کار کند.
4. **پلاگین ووکامرس بدون بیلد نصب شود، محصول و سفارش واقعی را بخواند، و تغییر با تأیید انجام دهد.**
5. اجرای zenproxy داخل اپ.
6. ایجنت بتواند فایل‌ها را ویرایش کند، تست اجرا کند، لاگ بخواند و خودش یک پلاگین بنویسد و (با تأیید) نصب کند.
7. همان هسته روی Ubuntu VPS هم اجرا شود.
8. APK فقط پوستهٔ WebView + موتور native + `boot.html` + باینری ثابت Aether (در فاز پایانی ۲۱) باشد؛ هیچ plugin/ui/core/کد دامنه داخلش نباشد.
9. نصب تازه با `boot.html` از کاتالوگ v2، `core`/`ui`/پلاگین‌ها را با بررسی `sha256` نصب کند و اپ کامل بالا بیاید.
10. ایجنت داخل اپ فایل‌های `filesDir/ui/**` را بخواند/ویرایش کند، با تأیید apply کند و با reload تغییر دیده شود؛ UI خراب خودکار برگردد.
11. ایجنت بتواند core/UI/پلاگین را از کانال dev آپدیت کند و در خرابی به `previous` برگرداند — همه بدون بیلد APK.
12. همهٔ ردیف‌های ماتریس بخش ۳٫۵ از ابزارهای ایجنت قابل انجام باشند؛ فقط موتور native/APK و مقادیر خام رازها استثنا هستند.
13. storage روی اندروید از طریق host function موتور native (SQLite) باشد و هیچ sidecar در مسیر اندروید اجرا نشود.
14. همهٔ ارتباط HTTP (UI، ایجنت، CLI، پلاگین‌ها) از یک شاهراه لوپ‌بک با احراز هویت عبور کند و Kotlin فقط از طریق JNI باریک (توکن/چرخهٔ عمر/Keystore) با موتور حرف بزند.
15. (فاز پایانی ۲۱) همهٔ ترافیک خارجی هارنس (مدل، ووکامرس، MCP، ابزار HTTP، zenproxy، آپدیت بسته‌ها) از Aether عبور کند؛ با خاموش/خرابی Aether و `require_aether=true` هیچ درخواست خارجی مستقیم نرود و UI/loopback سالم بماند؛ config از فایل/UI بدون APK تغییر کند.

## ۸. تصمیم‌های فاز ۰

1. ریپوی جدید `rust-ai-shop` از صفر؛ اپ فعلی فقط رفرنس. (تأیید شد)
2. ABI: فقط `arm64-v8a` در ابتدا. (تأیید شد)
3. UI: Kotlin/Compose به‌عنوان پوسته. (تأیید شد)
4. هسته: فقط رجیستری؛ ایجنت و مدل و ابزار و **ووکامرس** پلاگین. (تأیید شد)
5. runtime بوت‌استرپ اولیه: extism/wasmtime؛ در صورت شکست روی اندروید، wasmer یا QuickJS-WASM.
6. برای zenproxy: **بازنویسی WASM در Rust** (تصمیم کاربر: nodejs-mobile حذف شد)؛ جایگزین‌ها: rquickjs یا sidecar با باینری node بسته‌بندی‌شده.

## ۹. تصمیم‌های معماری نسل ۲ (بازنگری‌شده)

1. **UI:** WebView + Preact + htm بدون بیلد؛ فایل‌های `ui/` روی دیسک و بستهٔ `ui.zip` از کاتالوگ. Compose تا پایان فاز ۱۴ حذف می‌شود. (جایگزین تصمیم ۳ فاز ۰)
2. **APK:** فقط پوستهٔ باریک WebView + موتور native (`wasmtime` مستقیم + host functionها + Keystore) + `boot.html` + باینری ثابت Aether (فاز ۲۱ پایانی)؛ بدون plugin/ui/core.
3. **همه‌چیز از کاتالوگ v2:** `core`، `ui` و پلاگین‌ها بسته‌های `kind`-دار با `sha256` و کانال‌های `stable`/`dev` هستند.
4. **موتور WASM:** `wasmtime` مستقیم با precompile/AOT؛ extism به‌تدریج حذف می‌شود.
5. **شاهراه واحد HTTP:** همهٔ درخواست‌های HTTP (UI، ایجنت، CLI، پلاگین‌ها، تونل دیباگ) از یک listener لوپ‌بک و `handle_http` در `core` عبور می‌کنند؛ Kotlin با JNI فقط موتور/WebView/Keystore/توکن را کنترل می‌کند و داده را از HTTP می‌گیرد. (پاسخ به تصمیم کاربر دربارهٔ `host::serve` و مرز JNI)
6. **storage:** SQLite به‌عنوان host function پایهٔ موتور native؛ sidecar فقط سرور/دسکتاپ.
7. **aether (فاز ۲۱ پایانی):** Aether واقعی (همان کلاینت userspace WARP که پلاگین `dsh-aether` اجرا می‌کند) **بدون TUN/root** کار می‌کند و SOCKS5/HTTP CONNECT محلی می‌دهد؛ روی اندروید باینری native arm64 آن داخل APK (`lib/arm64-v8a/aether`) به‌صورت ثابت قرار می‌گیرد و موتور native آن را supervise می‌کند؛ config در `filesDir/aether/aether.conf` قابل ویرایش است و با restart اعمال می‌شود. همهٔ ترافیک خارجی هارنس از پروکسی Aether عبور می‌کند (`require_aether=true`، fail-closed)؛ **VpnService لازم نیست** و فرض قبلی آن منسوخ است. به‌روزرسانی خود باینری Aether نیاز به APK جدید دارد؛ config/UI/کنترلر بدون APK تغییر می‌کند.
8. **اصل الزامی ویرایش‌پذیری ایجنت:** در پایان هر فاز، ایجنت باید همهٔ اجزای قابل‌تغییر آن فاز را بخواند/ویرایش/اعمال/برگرداند (بخش ۳٫۵)؛ عملیات حساس با تأیید کاربر و خرابی با برگشت خودکار.
9. **مدیریت فایل:** دسترسی دیسک به‌صورت host function `fs` با scope در موتور native؛ ابزارها و routeهای `/files/*` در پلاگین WASM `tool-fs` از کاتالوگ؛ صفحهٔ فایل‌ها در UI از همان HTTP؛ Kotlin فقط برای SAF/اشتراک‌گذاری/Downloads و انتخاب فایل سیستمی — هیچ منطق مدیریت فایل در Kotlin نیست.
