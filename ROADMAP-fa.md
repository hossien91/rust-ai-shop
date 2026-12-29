# نقشه راه rust-ai-shop

**هدف:** یک هستهٔ Rust که فقط **رجیستری** است و همهٔ قابلیت‌ها (ایجنت، مدل، ابزارها، فروشگاه ووکامرس، MCP، درگاه‌ها، zenproxy، aether) به‌صورت پلاگین روی آن سوار می‌شوند؛ نصب/حذف/آپدیت/عیب‌یابی بدون بیلد مجدد اپ.

**اپ مرجع:** `leverpol9797/ai-shop-manager` (اندروید Kotlin/Compose، ۸ ماژول Gradle، موتور KMP Agent Runtime). این ریپو فقط برای خواندن و مقایسه است؛ بازنویسی اینجاست.

**وضعیت:** فازهای ۰ تا ۵ انجام شده‌اند: scaffold و CI، `kernel` نهایی، `host` با
نصب/امضا/rollback/doctor، runtime WASM (extism)، runtime sidecar با مانیفست
امضاشده، و فاز ۵ با `config`/`secrets`/`storage-sqlite`: پیکربندی typed با
`--config`، trait `Secrets` در plugin-sdk، و انتخاب backend ذخیره‌سازی که
`sqlite` را به‌صورت sidecar بالا می‌آورد و هنگام boot به سرویس `storage`
تبدیل می‌کند. فاز ۶ هم دو بخش نرم‌افزاری‌اش تمام است: `model-openai` (کلاینت
WASM)، **پل سرویس** (`host_call_service` + `Capability::Service`) با دستور
`call`، و پلاگین `agent` (حلقهٔ نوبت، registry ابزار، نشست در kv)؛ و
`host-android` (JNI/Keystore، cdylib) هم ساخته شد؛ فقط اجرای
نوبت واقعی روی دستگاه/شبیه‌ساز مانده. فاز ۷ (چهار پلاگین ابزار) انجام شد و
فاز ۸ هم پلاگین `mcp` را با handshake و ابزارهای connect/list/call ساخته و
در CI سبز کرده؛ فقط اتصال به یک سرور MCP واقعی مانده. فاز ۹ (مختومه) هم پلاگین
`store-woo` (کلاینت REST `wc/v3` با ابزارهای محصول/سفارش/موجودی/دسته‌بندی و
اعتبارنامه از secrets) و پل HTTP (`host::serve`) را ساخته که ابزارها را به
کلاینت‌ها (مثل UI کاتلین) می‌رساند؛ CI سبز است، اتصال به فروشگاه واقعی
`rustshop.kesug.com` با حل چالش ضدربات AES تأیید شد (خواندن و نوشتن محصول
از مسیر پل، با گیت تأیید دو مرحله‌ای برای ابزارهای نوشتنی). بقیه نقشه
در انتظار است.

**مدیریت پلاگین در زمان اجرا:** `PluginRouter` حالا بدون بیلد دوباره و بدون
ری‌استارت، بسته‌ها را نصب/حذف/فعال/غیرفعال/بارگذاری مجدد می‌کند. `GET /plugins`
وضعیت واقعی هر بسته را برمی‌گرداند (`loaded` / `disabled` / `failed` همراه با
نسخه و خطای بارگذاری) و مسیرهای `POST /plugins/install` (از `archive_base64`،
`url` یا `dir`)، `POST /plugins/reload`، `POST /plugins/{id}/enable|disable` و
`DELETE /plugins/{id}` روی پل HTTP اضافه شدند. خطای یک بسته (مانیفست خراب یا نبود
wasm) دیگر بوت را متوقف نمی‌کند؛ همان بسته با وضعیت `failed` گزارش می‌شود و سرور
حتی با صفر پلاگین بالا می‌آید تا نصب/تعمیر از همان مسیر انجام شود. همین عملیات
به‌صورت سرویس میزبان `plugin` (`plugin.list` / `plugin.install` /
`plugin.uninstall` / `plugin.enable` / `plugin.disable` / `plugin.reload`) روی
پل سرویس منتشر شد تا ایجنت هم از طریق `tool.call` به آن برسد.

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
| چارچوب اپ اندروید | Kotlin/Compose به‌عنوان پوسته؛ هسته Rust از طریق JNI | بازنویسی UI اندروید در Rust یعنی از دست دادن Compose و Keystore/Room |
| مرز پلاگین | WASM با [extism](https://github.com/extism/extism) + host functionهای capability-based | سندباکس واقعی، پلاگین به هر زبان (Rust/JS/Go...) |
| ایجنت | پلاگین `agent` (حلقهٔ نوبت، registry ابزار، تأیید، نشست) | قابل حذف/تعویض/آپدیت بدون بیلد |
| کلاینت مدل | پلاگین `model-openai` (WASM؛ transport از طریق `host_http`، تایپ‌ها الگوبرداری از `async-openai`، کلید از `host_secret`؛ [rig](https://github.com/0xPlaygrounds/rig) اختیاری) | بدون crate شبکه در خود پلاگین؛ همان capabilityهای `http`/`secrets` |
| MCP | پلاگین `mcp` با [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | رسمی |
| **ووکامرس** | **پلاگین `store-woo` (WASM) که سرویس `store` و ابزارهای فروشگاه را فراهم می‌کند؛ کلیدها در Keystore، HTTP فقط به دامنهٔ فروشگاه** | **بدون بیلد قابل نصب/آپدیت است و اگر خاموش باشد اپ باز می‌شود** |
| ذخیره‌سازی | پلاگین `storage-sqlite` (rusqlite) یا JSONL | قابل تعویض بدون دست‌زدن به هسته |
| تنظیمات/کلیدها | Keystore اندروید از طریق پوسته Kotlin؛ در Rust فقط trait | کلید هرگز در Rust یا فایل‌های معمولی نماند |
| اجرای zenproxy | **پلاگین WASM: بازنویسی پل OpenAI-compatible در Rust** (تصمیم کاربر: nodejs-mobile حذف شد) | بدون زمان‌اجرای Node روی اندروید؛ سندباکس واقعی؛ جایگزین‌ها: rquickjs (JS درون‌فرآیند) یا sidecar با باینری node بسته‌بندی‌شده (محدودیت exec اندروید باید راستی‌آزمایی شود) |
| aether | پلاگین native با باینری‌های arm64 | بدون بیلد هسته |
| UI | Kotlin/Compose (پوسته)؛ هیچ UI در Rust | Compose، فونت فارسی، RTL و Keystore |

## ۳. ساختار crateها

```
rust-ai-shop/
  Cargo.toml            (workspace)
  crates/
    kernel/             # فقط رجیستری: سرویس، پلاگین، capability، رویداد (no I/O)
    host/               # باینری/کتابخانهٔ بوت: بارگذاری manifest، اجرای پلاگین‌ها، CLI/JSON-RPC
    host-android/       # JNI (cdylib) برای پوستهٔ Kotlin
  plugins/
    runtime-wasm/       # سندباکس WASM (extism) - پیاده‌سازی PluginRuntime
    runtime-native/     # مدیریت sidecarهای native (aether و غیره)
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
    aether/             # پلاگین native: aether
    gateway-telegram/   # درگاه پیام‌رسان (نمونه)
  apps/
    android/            # پوستهٔ Kotlin/Compose (رفرنس: ai-shop-manager)
    server/             # باینری اختیاری Ubuntu VPS
```

**قواعد وابستگی:** `kernel` به هیچ crate داخلی وابسته نیست. پلاگین‌ها فقط به `kernel` (و کتابخانه‌های خودشان) وابسته‌اند. `host` به `kernel` وابسته است. هیچ پلاگینی به `host` وابسته نیست. `host-android` فقط نقاط ورود JNI را صادر می‌کند.

### پلاگین ووکامرس (`store-woo`) در یک نگاه

- **نوع:** WASM (extism) تا سندباکس شود؛ فقط با capabilityهای `http(["<دامنهٔ فروشگاه>"])`، `secrets`، `kv` و `log`.
- **سرویس‌ها:** `store` (تایپ مشترک در `kernel`/crate مشترک) برای استفادهٔ سایر پلاگین‌ها و `store-tools` برای ابزارهای ایجنت.
- **وریانت‌ها:** خواندن محصولات/سفارش‌ها/مشتری‌ها/کوپن‌ها/گزارش‌ها؛ ساخت و ویرایش محصول؛ تغییر وضعیت سفارش؛ آپلود تصویر.
- **اعتبارنامه:** consumer key/secret هرگز در پلاگین یا فایل نیست؛ از طریق trait `Secrets` در پوستهٔ Kotlin از Keystore خوانده می‌شود.
- **شبکه:** فقط دامنهٔ فروشگاهی که کاربر تنظیم کرده؛ هیچ آدرس دیگری مجاز نیست.
- **نوشتن:** هر عملیات تغییردهنده (ساخت/ویرایش/حذف) پیش از اجرا تأیید کاربر با hash آرگومان‌ها می‌خواهد.
- **حذف:** با uninstall پلاگین، اپ باید بدون خطا باز شود؛ هیچ کد ووکامرس در هسته یا host نیست.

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
| ۱۱ | `aether` (باینری arm64 در assets) | SOCKS5 محلی روی دستگاه |
| ۱۲ | `gateway-telegram` | پیام از تلگرام به ایجنت برسد |
| ۱۳ | `apps/server` | همان هسته روی VPS اوبونتو |

## ۵. مدل امنیت

- پلاگین‌ها WASM سندباکس‌شده با capability صریح: `log`, `kv`, `http(hosts)`, `fs(scope)` (فقط نوشتن), `secrets`, `process(spawn با تأیید)`.
- **اصل «ایجنت همهٔ کد را می‌بیند»:** خواندن همیشه مجاز است (مثل دیدن هسته) ولی در محدودهٔ ریشهٔ پروژه/workspace که host تعیین می‌کند، نه کل دستگاه. نوشتن فقط در مسیرهایی که `fs` داده شده. ابزار `tool-fs` برای خواندن مجوز نمی‌خواهد (جز محدودهٔ ریشه) و برای هر تغییر `fs` را بررسی می‌کند؛ در غیر این صورت خطای مجوز می‌دهد، نه سکوت.
- پلاگین native (aether و غیره) با manifest امضاشده و تأیید کاربر نصب می‌شود؛ نه هر فایل دلخواه.
- هسته هیچ کد پلاگینی را خودش اجرا نمی‌کند؛ تنها درِ ورود، host functionها هستند.
- مدل هرگز تأیید نمی‌دهد؛ تأیید به hash آرگومان‌ها گره خورده (همان اصل اپ فعلی).
- کلیدها فقط در Keystore اندروید (پوسته Kotlin)؛ هیچ کلیدی در Rust یا فایل‌های dep نماند. این شامل consumer key/secret ووکامرس هم می‌شود.
- هر پلاگین manifest نسخه/هش/امضا دارد؛ به‌روزرسانی فقط با تطبیق امضا.

## ۶. ریسک‌ها و کاهش

| ریسک | کاهش |
|---|---|
| wasmtime روی اندروید «کم‌آزمایش» است | فاز ۰/۳ روی CI واقعاً بیلد و اجرا شود؛ اگر شکست خورد، جایگزین: wasmer یا QuickJS-WASM |
| بازنویسی zenproxy ممکن است از رفتار اصلی دور شود | تست قراردادی: همان شکل درخواست/پاسخ OpenAI-compatible؛ پذیرش فاز ۱۰ با `/health` |
| حجم APK | زمان‌اجرای Node بسته‌بندی نمی‌شود (nodejs-mobile حذف شد)؛ پلاگین WASM چند مگابایت است |
| JNI و دو زبان | مرز باریک: فقط `host-android` با چند تابع |
| aether کلید WireGuard دارد | Keystore + فایل داخلی؛ هرگز در APK یا git |
| هستهٔ «فقط رجیستری» نتواند کافی باشد | سرویس‌های سیستمی (runtime، config، storage) هم پلاگین‌اند؛ bootstrap حداقلی در host |
| ووکامرس با کلید نامعتبر یا فروشگاه آفلاین | خطای ساختاریافته، retry محدود، و ابزار باید کلید/آدرس را از تنظیمات بخواند؛ هیچ‌گاه کلید در لاگ نرود |

## ۷. معیار نهایی «موفق»

1. `kernel` فقط رجیستری باشد (تست معماری CI) و هیچ کلمه‌ای از دامنه در آن نباشد.
2. نصب/حذف/آپدیت یک پلاگین بدون بیلد APK.
3. با خاموش‌کردن پلاگین `agent`، اپ باز شود و رجیستری/ذخیره‌سازی کار کند.
4. **پلاگین ووکامرس بدون بیلد نصب شود، محصول و سفارش واقعی را بخواند، و تغییر با تأیید انجام دهد.**
5. اجرای zenproxy داخل اپ.
6. ایجنت بتواند فایل‌ها را ویرایش کند، تست اجرا کند، لاگ بخواند و خودش یک پلاگین بنویسد و (با تأیید) نصب کند.
7. همان هسته روی Ubuntu VPS هم اجرا شود.

## ۸. تصمیم‌های فاز ۰

1. ریپوی جدید `rust-ai-shop` از صفر؛ اپ فعلی فقط رفرنس. (تأیید شد)
2. ABI: فقط `arm64-v8a` در ابتدا. (تأیید شد)
3. UI: Kotlin/Compose به‌عنوان پوسته. (تأیید شد)
4. هسته: فقط رجیستری؛ ایجنت و مدل و ابزار و **ووکامرس** پلاگین. (تأیید شد)
5. runtime بوت‌استرپ اولیه: extism/wasmtime؛ در صورت شکست روی اندروید، wasmer یا QuickJS-WASM.
6. برای zenproxy: **بازنویسی WASM در Rust** (تصمیم کاربر: nodejs-mobile حذف شد)؛ جایگزین‌ها: rquickjs یا sidecar با باینری node بسته‌بندی‌شده.
