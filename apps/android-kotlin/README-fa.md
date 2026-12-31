# پوستهٔ اندروید (WebView) — rust-ai-shop

این اپ یک پوستهٔ ثابت و نازک است، نه یک UI کامپایل‌شده. هیچ صفحهٔ Compose یا
منطق دامنه‌ای در Kotlin نیست: WebView ابتدا `boot.html` را از `assets` باز
می‌کند، موتور native Rust (`crates/host-android` + `host`) سرور HTTP محلی را
روی `http://127.0.0.1:8080` بالا می‌آورد و پس از آن همهٔ UI از دیسک
(`<filesDir>/ui/current/`) سرو می‌شود. `core`، `ui` و پلاگین‌ها در زمان اجرا از
کاتالوگ v2 نصب می‌شوند؛ APK هیچ‌کدام را در خود ندارد.

## ساختار

```text
apps/android-kotlin/
├── build.gradle.kts                  (root)
├── settings.gradle.kts
├── gradle/libs.versions.toml         AGP 8.13.2 / Kotlin 2.0.21
├── gradle/wrapper/                   Gradle wrapper
└── app/
    ├── build.gradle.kts              minSdk 26، targetSdk 34، compileSdk 35، JVM 17
    └── src/main/
        ├── AndroidManifest.xml
        ├── assets/boot.html          تنها asset؛ صفحهٔ راه‌انداز/تعمیر
        ├── java/ai/rustaishop/
        │   ├── MainActivity.kt       WebView، محدودسازی URLها، بک‌باتن
        │   └── core/
        │       ├── AndroidBridge.kt  پل JS با نام `android`
        │       ├── KeystoreBridge.kt رازها با AES-GCM در Android Keystore
        │       └── NativeBackend.kt  فراخوانی JNI و چرخهٔ بوت/نصب
        ├── res/xml/network_security_config.xml   cleartext فقط برای loopback
        └── res/...                   آیکون و تم
```

`libhost_android.so` (خروجی `cargo build -p host-android --release --target
aarch64-linux-android`) و `libc++_shared.so` (از NDK) هنگام بیلد CI در
`app/src/main/jniLibs/arm64-v8a/` قرار می‌گیرند. این دو کتابخانه در APK هستند،
اما هیچ plugin/ui/core/کد دامنه‌ای در APK نیست.

## جریان راه‌اندازی

1. `MainActivity` یک `WebView` می‌سازد و `file:///android_asset/boot.html` را
   بارگذاری می‌کند. ناوبری فقط به `http://127.0.0.1:8080/`،
   `http://localhost:8080/` و `file:///android_asset/` مجاز است.
2. `boot.html` با `window.android.bootStatus()` وضعیت موتور/core/ui را
   می‌پرسد و در صورت نیاز `bootStart()`، `bootInstallCore()` و
   `bootInstallUi()` را صدا می‌زند. `NativeBackend` موتور Rust را روی پورت
   ۸۰۸۰ راه می‌اندازد و در نصب تازه `core`/`ui` را از کاتالوگ v2 نصب می‌کند.
3. وقتی `<filesDir>/ui/current/index.html` آماده شد، `boot.html` با
   `window.android.openUi()` به `http://127.0.0.1:8080/ui/index.html`
   می‌رود. از این به بعد UI از دیسک می‌آید و می‌توان بدون بیلد APK ویرایشش کرد.
4. UI توکن Bearer را از `window.android.token()` می‌گیرد و همهٔ درخواست‌ها
   (از جمله `/call`، `/plugins`، `/packages`، `/ui/status`) را با
   `Authorization: Bearer` به همان سرور محلی می‌فرستد.

## پل `window.android` و watchdog

`AndroidBridge` فقط چیزهایی را عبور می‌دهد که WebView از HTTP نمی‌گیرد:

- `token()` — توکن Bearer که Rust ساخته است؛
- `uiReady(version)` — UI پس از اولین رندر صدا می‌زند؛
- `reload()`، `openUi()` و `bootStart()`؛
- `bootInstallCore()`، `bootInstallUi()` و `bootStatus()` (JSON رشته‌ای)؛
- `secretHas(name)`، `secretSet(name, value)` و `secretDelete(name)` — رازها
  فقط نوشته، بررسی یا حذف می‌شوند و هرگز خوانده یا لاگ نمی‌شوند.

پس از شروع بارگذاری هر صفحهٔ `/ui/`، `onUiPageStarted` یک watchdog پنج‌ثانیه‌ای
را دوباره فعال می‌کند. اگر `uiReady` تا آن موقع نرسد، پوسته پیام خطا نشان
می‌دهد، از طریق `NativeBackend.rollbackUi` نسخهٔ `previous` را به `current`
برمی‌گرداند، دوباره `ui/index.html` را بار می‌کند و خطا را گزارش می‌دهد.

`KeystoreBridge` رازها را با کلید AES-GCM نگهداری‌شده در Android Keystore
رمز می‌کند و ciphertext را در SharedPreferences خصوصی اپ نگه می‌دارد. مقدار
خام راز هرگز به UI یا لاگ نمی‌رود. `NativeBackend` فقط تابع‌های JNI زیر را از
`host-android` صدا می‌زند: شروع سرور، خواندن توکن، `uiReady`، نصب core/ui، و
rollback رابط کاربری.

## workspace و export به Downloads (فاز ۲۰)

- موتور، workspace را در `<filesDir>/workspace` نگه می‌دارد (`dataDir` برابر
  `<filesDir>/data` است). پلاگین `tool-fs` همهٔ عملیات فایل را از طریق HTTP و
  host function `fs` روی همین ریشه انجام می‌دهد؛ Kotlin هیچ منطق فهرست/جست‌وجو/
  ویرایش فایل ندارد.
- دکمهٔ «ذخیره در Downloads» در صفحهٔ «فایل‌ها» فقط `POST /files/export` را صدا
  می‌زند. `host-android` این درخواست را از طریق `AndroidExportSink` به متد
  استاتیک `AndroidBridge.exportToDownloads(name, mime, bytes)` می‌رساند (این
  متد در `window.android` نیست و UI مستقیماً آن را صدا نمی‌زند). `null` یعنی
  موفقیت و رشتهٔ غیرnull پیام خطای قابل نمایش است.
- **API 29+:** نوشتن با `MediaStore.Downloads` و
  `RELATIVE_PATH = Download/rustaishop/`، با `IS_PENDING` و حذف ردیف در صورت
  خطا؛ هیچ مجوز حافظه‌ای لازم نیست. **API 26–28:** نوشتن در
  `Environment.DIRECTORY_DOWNLOADS/rustaishop/` با مجوز
  `WRITE_EXTERNAL_STORAGE` که در مانیفست فقط تا `maxSdkVersion="28"` اعلام شده
  است. `MANAGE_EXTERNAL_STORAGE` و `READ_EXTERNAL_STORAGE` وجود ندارند.
- نام فایل پیش از نوشتن در Kotlin (و همچنین در host) sanitize می‌شود؛ مسیر مقصد
  در مسیر مجاز بررسی می‌شود و موفقیت/خطا در Logcat با نام امن فایل ثبت می‌شود.
  پیام نتیجه/خطا از طریق پاسخ HTTP به UI برمی‌گردد.
- ورود فایل از سرور/دسکتاپ با `POST /files/import` و فقط HTTPS و میزبان‌های
  allowlist انجام می‌شود؛ فایل روی گوشی در `filesDir/workspace` می‌نشیند و سپس
  قابل export است. تست واقعی MediaStore/مسیر قدیمی نیازمند دستگاه یا امولاتور
  است و در این تغییرات اجرا نشده است.

## صفحهٔ تنظیمات پلاگین‌ها

تب «افزونه‌ها» هر پلاگین نصب‌شده را به‌صورت کارت نشان می‌دهد؛ با لمس کارت،
صفحهٔ جزئیات آن با دکمه‌های فعال/غیرفعال، حذف و فرم تنظیمات باز می‌شود. فرم از
روی بلوک `[[config]]` در `plugin.toml` همان پلاگین ساخته می‌شود (خروجی
`GET /plugins` فیلد `config` هر پلاگین را برمی‌گرداند)، پس پلاگین‌های بدون این
بلوک فقط پیام «فیلد تنظیماتی اعلام نشده» را نشان می‌دهند.

- فیلدهای `text`، `number` و `boolean` یک‌جا به ابزار `config_tool` پلاگین
  فرستاده می‌شوند (اگر پلاگین `config_read_tool` داشته باشد، مقدار فعلی هنگام
  باز شدن فرم خوانده و پر می‌شود). نمونه: `model.configure` در
  `model-openai` و `store.configure` در `store-woo`.
- فیلدهای `kind = "secret"` هرگز از HTTP محلی رد نمی‌شوند: مقدارشان با
  `window.android.secretSet(key, value)` مستقیم در Android Keystore ذخیره
  می‌شود، با `window.android.secretDelete(key)` حذف می‌شود و پلاگین همان را
  با نام `key` از سرویس `secrets` می‌خواند. برای همین، `key` فیلد secret
  باید دقیقاً نام secret مورد انتظار پلاگین باشد (مثل `openai_api_key`،
  `zen_api_key` یا `wc_consumer_key`).
- host نوع فیلد را محدود نمی‌کند: `kind` هر رشته‌ای می‌تواند باشد و ویژگی‌های
  اضافه (مثل `options` یا `placeholder`) دست‌نخورده به UI می‌رسند. UI فعلی
  نوع‌های `text`، `number`، `boolean` و `secret` را می‌شناسد و نوع ناشناخته را
  با هشدار به‌صورت کادر متنی نشان می‌دهد. پس ویجت جدید فقط با تغییر
  `ui/app.js` و `plugin.toml` (بدون APK تازه) اضافه می‌شود.

نمونهٔ اعلام فرم در `plugin.toml`:

```toml
config_tool = "model.configure"       # ابزاری که فیلدهای غیر-secret را ذخیره می‌کند
config_read_tool = "model.configure"  # اختیاری: ابزاری که مقدار فعلی را برمی‌گرداند

[[config]]
key = "base_url"
label = "آدرس API"
kind = "text"
required = true
default = "https://api.openai.com/v1"

[[config]]
key = "openai_api_key"
label = "کلید API"
kind = "secret"
```

## تأیید و مجوزها

- مسیرهای نوشتن حساس (storage write، `ui.apply/rollback`، مدیریت پلاگین،
  نصب/rollback بسته‌ها و نوشتن/حذف/export/import فایل) از گیت تأیید دومرحله‌ای
  می‌گذرند و توکن فقط در HTTP
  (`POST /call` یا `/plugins/*` و `/packages/*`) پذیرفته می‌شود. ایجنت از طریق
  `tool_call` نمی‌تواند این نوشتن‌ها را انجام دهد (پل سرویس fail-closed است).
- `ui.apply` و `ui.rollback` در صفحهٔ پلاگین‌ها/بسته‌ها با دیالوگ تأیید UI
  انجام می‌شوند.
- cleartext فقط برای `127.0.0.1`/`localhost`/`10.0.2.2` مجاز است؛ هر میزبان
  دیگری باید HTTPS باشد (`network_security_config.xml`).

## تونل دیباگ

برای دسترسی از کامپیوتر به سرور دستگاه:

```bash
adb forward tcp:18080 tcp:8080
curl http://127.0.0.1:18080/health
```

مسیرهای محافظت‌شده توکن Bearer می‌خواهند. برای تست محلی، توکن را از
`window.android.token()` (مثلاً با `chrome://inspect` روی WebView دیباگ) بگیرید
یا از یک تونل احراز هویت‌شده استفاده کنید. توکن را مثل هر رمز دیگری محافظت
کنید و آن را در لاگ یا URL قرار ندهید.

## بیلد و تست

پیش‌نیاز: JDK 17+، Android SDK با platform `android-35` و build-tools
`35.0.0`، و NDK با `libc++_shared.so` برای `arm64-v8a`.

```bash
cd apps/android-kotlin
./gradlew :app:assembleDebug
```

در CI (job `android-app`) ترتیب کارها چنین است:

1. `cargo build -p host-android --release --target aarch64-linux-android`
2. audit پوسته: منابع فقط چهار فایل Kotlin و `assets/boot.html` باشند و
   `.wasm/.zip/.toml/.so` یا پیکربندی native در Gradle نباشد؛
3. stage کردن `libhost_android.so` و `libc++_shared.so` در `jniLibs`؛
4. `./gradlew :app:assembleDebug`؛
5. audit محتوای APK: فقط `assets/boot.html`، چهار کلاس Kotlin (در dex) و دو
   کتابخانهٔ native؛ هر plugin/ui/core یا فایل بسته‌بندی‌شده باعث خطا می‌شود.

`gradlew :app:testDebugUnitTest` را می‌توان اجرا کرد، اما در حال حاضر تست واحد
Kotlin در این پوسته وجود ندارد؛ تست‌های واقعی در سمت Rust/HTTP و تست‌های
end-to-end در `crates/host/src/serve.rs` هستند. `compileSdk = 35` است چون در
محیط توسعه فقط `android-35` نصب بود؛ با نصب `android-34` می‌توان آن را ۳۴ کرد.
