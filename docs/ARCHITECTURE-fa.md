# معماری Rust AI Shop

این سند جزئیات داخلی هسته و میزبان را توضیح می‌دهد. تصویر کلی محصول در
[README-fa.md](../README-fa.md) و طراحی بلندمدت در
[ROADMAP-fa.md](../ROADMAP-fa.md) آمده است. هرچه اینجا می‌خوانید از سورس فعلی
`crates/kernel/src/*.rs` و `crates/host/src/*.rs` و از نقشه راه گرفته شده است.

## ۱. تصویر کلی

```text
                    ┌──────────────────────────────────────────┐
                    │            host  (crates/host)           │
                    │  I/O، کشف plugin.toml، CLI، built-ins     │
                    │  ┌────────────────────────────────────┐  │
                    │  │      kernel  (crates/kernel)       │  │
                    │  │  Registry                          │  │
                    │  │   ├─ plugins  (Manifest، وضعیت)    │  │
                    │  │   ├─ services (provide / require)  │  │
                    │  │   ├─ grants   (Capability)         │  │
                    │  │   └─ events   (LifecycleEvent)     │  │
                    │  └────────────────────────────────────┘  │
                    └───────┬───────────────────────┬──────────┘
                            │                       │
        ┌───────────────────┴──────┐      ┌─────────┴───────────────┐
        │ built-in plugins         │      │ external plugins        │
        │ (in-process, فعلاً)      │      │ (پوشه + plugin.toml)     │
        │  log-jsonl    -> log     │      │  agent                  │
        │  storage-jsonl-> storage │      │  store-woo -> store     │
        └──────────────────────────┘      └─────────────────────────┘
                            │
                 ┌──────────┴───────────┐
                 │ data/                │
                 │  host.log.jsonl      │
                 │  storage.json        │
                 └──────────────────────┘
```

`host` تنها جایی است که I/O انجام می‌دهد. `kernel` هیچ فایل، شبکه یا runtime
ندارد.

## ۲. قواعد وابستگی

این قواعد در نقشه راه صریحاً آمده‌اند:

- `kernel` به هیچ crate داخلی وابسته نیست. وابستگی‌های آن فقط کتابخانه‌های خالص
  است: `semver`، `serde` و `thiserror` (و `toml` فقط به‌عنوان dev-dependency برای
  تست parse مانیفست).
- پلاگین‌ها فقط به `kernel` (و کتابخانه‌های خودشان) وابسته‌اند.
- `host` به `kernel` وابسته است.
- هیچ پلاگینی به `host` وابسته نیست.
- `host-android` فقط نقاط ورود JNI را صادر می‌کند و در `libhost_android.so` لینک می‌شود.

قاعدهٔ بوت‌استرپ: `host` برای بالا آوردن اولین پلاگین به یک runtime پایه نیاز
دارد؛ این runtime در `host` تعبیه می‌شود و بعد از بالا آمدن، خودِ runtime هم
می‌تواند به‌صورت پلاگین جایگزین شود.

تست معماری نقشه راه در CI (job `kernel-guard`) اجرا می‌شود: `cargo tree -p kernel`
فقط وابستگی‌های خالص را نشان دهد و هیچ‌کدام از کلمات `agent`، `openai`، `woo`،
`reqwest` یا `tokio` در سورس `kernel` نباشد.

در workspace: `resolver = "3"`، `edition = "2024"`، `rust-version = "1.85"` و
مجوز `Apache-2.0`. هر دو crate با `#![forbid(unsafe_code)]` شروع می‌شوند.

## ۳. چهار مسئولیت kernel

طبق مستند `kernel/src/lib.rs` (و بخش ۰ نقشه راه):

1. **سرویس‌ها** (`service.rs`، `registry.rs`) — ثبت و یافتن سرویس با نام و نسخه:
   `provide` / `require`.
2. **پلاگین‌ها** (`manifest.rs`، `registry.rs`) — مانیفست، شناسه، نسخه،
   وابستگی‌ها و حالت چرخهٔ عمر.
3. **grantها** (`capability.rs`، `registry.rs`) — هر پلاگین فقط capabilityهایی
   را می‌گیرد که در مانیفست خواسته است.
4. **رویدادها** (`event.rs`) — `loaded` / `started` / `stopped` / `failed`.

هیچ‌کدام از این‌ها I/O یا منطق دامنه نیست.

## ۴. ماشین حالت چرخهٔ عمر

`PluginState` در `kernel/src/registry.rs`:

```rust
pub enum PluginState {
    Registered,
    Loaded,
    Started,
    Stopped,
    Failed(String),
}
```

نمودار حالت (از مستند خود سورس):

```text
registered -> loaded -> started -> stopped -> started
      \           \         \
       `-----------+---------+--> failed
```

جدول انتقال‌های مجاز (تابع `Inner::transition`):

| از | به | چه زمانی |
|---|---|---|
| `Registered` | `Loaded` | `load` پس از بررسی اینکه همهٔ وابستگی‌ها ارائه‌دهنده دارند |
| `Loaded` | `Started` | `start` پس از بررسی وابستگی‌های started و سرویس‌های provideشده |
| `Stopped` | `Started` | `start` مجدد |
| `Started` | `Stopped` | `stop` |
| `Registered` / `Loaded` / `Started` / `Stopped` | `Failed(_)` | `fail` |

هر انتقال دیگر `KernelError::InvalidTransition { plugin, from, to }` می‌دهد.
`Failed` هیچ‌گاه به حالت دیگری برنمی‌گردد؛ در تست
`lifecycle_transitions_are_enforced` هم همین رفتار بررسی می‌شود.

برخی قواعد اضافه در همان‌جا اعمال می‌شوند:

- `unregister` روی پلاگین `Started` مجاز نیست (همان `InvalidTransition` با مقصد
  `unregistered`) و اگر پلاگین دیگری به آن وابسته باشد `PluginInUse` می‌دهد.
- `stop` اگر پلاگینی که started است به آن وابسته باشد `PluginInUse` می‌دهد.
- `provide` فقط در حالت `Loaded` یا `Started` مجاز است.

### ۴.۱ فعال/غیرفعال (enable/disable) بدون حذف

به‌جای افزودن `PluginState::Disabled`، یک فیلد `enabled: bool` به رکورد پلاگین
اضافه شده و در `PluginSummary.enabled` دیده می‌شود. دلیل: ماشین حالت دست‌نخورده
می‌ماند (پلاگین غیرفعال همان `Stopped` یا قبل از آن است) و تاریخچهٔ چرخهٔ عمر و
`Failed(reason)` از دست نمی‌رود؛ enable/disable یک محور جدا از state است.

- `Registry::disable(plugin)`: اگر پلاگین started باشد اول `stop` می‌شود. اگر
  پلاگینی که started است به آن وابسته باشد، کل عملیات با `PluginInUse` رد
  می‌شود و هیچ چیز تغییر نمی‌کند (همان قاعدهٔ `stop`). رکورد و مانیفست می‌مانند،
  ولی سرویس‌هایش از `require`/`service` خارج می‌شوند و پلاگین نمی‌تواند
  `load`/`start`/`provide` کند (`PluginDisabled`).
- `Registry::enable(plugin)`: فقط پرچم را برمی‌گرداند؛ سرویس‌ها دوباره دیده
  می‌شوند و فراخواننده باید دوباره `load`/`start` کند.
- `startup_order` از گراف ایستا (همهٔ پلاگین‌های ثبت‌شده) استفاده می‌کند تا یک
  پلاگین غیرفعال کل ترتیب را خراب نکند؛ `boot` پلاگین غیرفعال را رد می‌کند و
  وابسته‌هایش یکی‌یکی با خطای روشن شکست می‌خورند.
- `status_lines` برای پلاگین غیرفعال به‌جای state، `disabled` چاپ می‌کند.

### ۴.۲ آپدیت درجا: `Registry::replace_manifest`

قواعد دقیق (همه قبل از هر تغییری بررسی می‌شوند):

1. پلاگین با `id` در مانیفست جدید باید ثبت شده باشد (`PluginNotRegistered`).
2. نباید `Started` باشد (`UpdateRejected`؛ اول stop کنید) و نباید `Failed` باشد
   (شکست نهایی است؛ باید unregister و دوباره register شود).
3. هر سرویسی که قبلاً provide می‌کرد باید در مانیفست جدید هم باشد.
4. هر بازهٔ `requires` وابسته‌های ثبت‌شده باید با نسخهٔ جدید (و قبلی) سازگار
   بماند؛ نام سرویس‌های provideشده عوض نمی‌شوند، فقط نسخه می‌تواند عوض شود.
5. نام سرویس تازه‌ای که provide می‌شود نباید قبلاً ادعا شده باشد.

در صورت موفقیت: ورودی‌های سرویس قدیمی حذف، state به `Registered` ریست (تا
چرخهٔ `load`/`provide`/`start` مثل نصب تازه اجرا شود)، مانیفست جایگزین و
grantهای مربوط به capabilityهایی که دیگر درخواست نشده‌اند حذف می‌شوند. grant
جدیدی خودکار داده نمی‌شود. پرچم `enabled` حفظ می‌شود. خطا همیشه
`KernelError::UpdateRejected { plugin, reason }` است و registry دست‌نخورده
می‌ماند.

## ۵. سرویس‌ها: provide/require با نام + نسخه + نوع

`Service` هر تایپ `Any + Send + Sync` است؛ خود تایپ نقش interface را دارد، پس
پلاگین‌ها روی تایپ مشترک توافق می‌کنند:

```rust
pub trait Service: Any + Send + Sync {}
impl<T: Any + Send + Sync> Service for T {}
```

- `Registry::provide<T: Service>(&self, plugin: &PluginId, name: &str, version: Version, service: Arc<T>)`
  سرویس را ثبت می‌کند. پیش از آن باید:
  - پلاگین در حالت `Loaded` یا `Started` باشد؛
  - مانیفست همان سرویس را با **دقیقاً** همان نسخه اعلام کرده باشد
    (`KernelError::ServiceNotDeclared`)؛
  - سرویس قبلاً ثبت نشده باشد (`ServiceAlreadyProvided`).
  موفقیت یک `LifecycleEvent::ServiceProvided { plugin, service, version }` ثبت
  می‌کند.
- `Registry::require<T: Service>(&self, name: &str, required: &VersionReq) -> Result<Arc<T>, KernelError>`
  سرویس را با نام پیدا می‌کند، بازهٔ نسخه را بررسی می‌کند و در نهایت `downcast` به
  تایپ `T`:
  - نبود نام: `ServiceMissing`
  - نسخهٔ نامنطبق: `ServiceVersionMismatch { name, found, required }`
  - تایپ اشتباه: `ServiceTypeMismatch { name }`
- `Registry::service(name)` یک `ServiceInfo { name, version, provider }` برمی‌گرداند.

نکته: `T` باید تایپ مشخص و `Sized` باشد؛ آروین `Arc<dyn Trait>` بدون `unsafe`
قابل downcast مجدد نیست. به همین دلیل registry تایپ‌های مشترک را به‌عنوان سرویس
می‌شناسد.

سرویس‌های یک پلاگین با `unregister` او حذف می‌شوند.

## ۶. capabilityها و رشته‌های مانیفست

`Capability` در `kernel/src/capability.rs`:

```rust
pub enum Capability {
    Log,
    Kv,
    Http(Vec<String>),
    Fs(Vec<String>),
    Secrets,
    Process,
}
```

مانیفست‌ها آن‌ها را به‌صورت رشته می‌نویسند و `Capability::parse` آن‌ها را می‌خواند:

| رشته | معنا |
|---|---|
| `log` | نوشتن در لاگ ساختاریافته |
| `kv` | نگهداری مقدارهای کوچک در key-value store میزبان |
| `secrets` | خواندن secretهای نام‌دار (کلید API، توکن) از secret store |
| `process` | spawn فرآیند (همیشه پشت تأیید کاربر) |
| `http:host1,host2` | HTTP فقط به دامنه‌های فهرست‌شده (فهرست با `,` جدا می‌شود) |
| `fs:root` | خواندن/نوشتن فایل فقط زیر ریشه‌های فهرست‌شده |

`http:` یا `fs:` بدون مقدار خطای `InvalidCapability` است؛ همین‌طور هر رشتهٔ
ناشناخته مثل `network`. `Display` هم همان رشته را برمی‌گرداند (مثلاً
`http:a.test`). در `Manifest` این‌ها `BTreeSet<Capability>` هستند، پس تکراری‌ها
حذف و ترتیب قطعی می‌شوند.

اعطا با `Registry::grant(plugin, capability)` انجام می‌شود:
- اگر capability در مانیفست نباشد: `CapabilityNotRequested { plugin, capability }`؛
- در غیر این صورت در `granted` پلاگین ثبت و `LifecycleEvent::Granted` صادر
  می‌شود.

kernel فقط grantها را نگه می‌دارد؛ اجرای واقعی مجوزها (host functionها) در runtime
پلاگین است. در `host::builtin` هر built-in دقیقاً همان capabilityهایی را می‌گیرد
که در مانیفستش خواسته است.

## ۷. مانیفست و بسته‌بندی پلاگین

`Manifest`:

```rust
pub struct Manifest {
    pub id: PluginId,
    pub name: String,
    pub version: Version,
    pub provides: BTreeMap<String, Version>,
    pub requires: BTreeMap<String, VersionReq>,
    pub capabilities: BTreeSet<Capability>,
}
```

- `provides`: نام سرویس → نسخهٔ دقیقی که پلاگین ثبت خواهد کرد.
- `requires`: نام سرویس → بازهٔ نسخهٔ پذیرفتنی (مثلاً `^1`).
- kernel هیچ فایل نمی‌خواند؛ `host` مانیفست را از TOML می‌خواند.

`PluginId` (در `id.rs`) باید حداکثر ۶۴ نویسه، فقط حروف کوچک ASCII، رقم، `-`،
`_` و `.` باشد و با حرف یا رقم شروع شود. مثلاً `agent` و `store-woo` مجازند و
`Agent`، `-agent`، `a b` و رشتهٔ ۶۵ نویسه‌ای نه.

بسته‌بندی: هر پلاگین **یک پوشه** است که فایل `plugin.toml` دارد. در `host`:

```rust
pub const MANIFEST_FILE: &str = "plugin.toml";
```

`host::discover(root)` همهٔ پوشه‌های زیر `root` را می‌خواند، پوشه‌های بدون
`plugin.toml` را رد می‌کند، هر مانیفست را با `toml::from_str` به `Manifest` تبدیل
می‌کند و نتیجه را بر اساس `PluginId` مرتب می‌کند تا کشف قطعی باشد. اگر خود `root`
وجود نداشته باشد، لیست خالی برمی‌گردد. خطای خواندن فایل `HostError::Io` و خطای
parse `HostError::Manifest` است.

نمونه‌های فعلی:

```toml
# plugins/agent/plugin.toml
id = "agent"
name = "Agent loop"
version = "0.1.0"
capabilities = ["log", "kv", "http:api.openai.com"]

[requires]
storage = "^1"
```

```toml
# plugins/store-woo/plugin.toml
id = "store-woo"
name = "WooCommerce store"
version = "0.1.0"
capabilities = ["log", "kv", "http:shop.example.com", "secrets"]

[provides]
store = "1.0.0"

[requires]
storage = "^1"
```

### فرم تنظیمات پلاگین (`[[config]]`)

پلاگینی که تنظیمات دارد فرمش را در همان `plugin.toml` اعلام می‌کند و
`host::plugin_config::PluginConfig` آن را می‌خواند؛ سپس `GET /plugins` فیلد
`config` را برای هر پلاگین (بارگذاری‌شده، غیرفعال یا failed) برمی‌گرداند و UI
فرم را بدون کد اختصاصی برای هر پلاگین رندر می‌کند. این بلوک بخشی از
`Manifest::canonical_bytes` نیست و امضای مانیفست را تغییر نمی‌دهد.

```toml
config_tool = "store.configure"       # ابزار ذخیره‌ی فیلدهای غیر-secret
config_read_tool = "store.settings"   # اختیاری: ابزار خواندن مقدار فعلی

[[config]]
key = "base_url"                      # کلید ورودی ابزار configure
label = "آدرس فروشگاه"
kind = "text"                         # رشتهٔ باز؛ تفسیرش با UI است
required = true
default = "https://shop.example.com"
hint = "فقط HTTPS"

[[config]]
key = "wc_consumer_key"               # نام secret در سرویس secrets
label = "Consumer Key"
kind = "secret"
```

فیلد `secret` هرگز از HTTP محلی رد نمی‌شود: UI مقدار را با
`window.android.secretSet(key, value)` در Keystore می‌نویسد، با
`window.android.secretDelete(key)` حذف می‌کند و پلاگین همان را با نام `key`
می‌خواند. فیلدهای دیگر یک‌جا به `config_tool` می‌روند و `config_read_tool`
(اگر باشد) مقادیر فعلی را برای پر کردن فرم برمی‌گرداند.

host عمداً فقط ناقل است: `kind` یک رشتهٔ باز است، `default` می‌تواند هر مقدار
TOML باشد و هر ویژگی ناشناختهٔ `[[config]]` (مثل `options` یا `placeholder`)
بدون تغییر در `GET /plugins` عبور می‌کند. بنابراین افزودن ویجت جدید (مثلاً
`select`) فقط به `plugin.toml` و `ui/app.js` نیاز دارد و APK جدید نمی‌خواهد؛
UI فعلی نوع‌های `text`، `number`، `boolean` و `secret` را می‌شناسد و نوع
ناشناخته را با هشدار به‌صورت کادر متنی نشان می‌دهد. خطای اسکیمای تنظیمات هم
باعث unload شدن پلاگین نمی‌شود؛ فقط آن پلاگین فرم تنظیماتش را از دست می‌دهد.

## ۸. حل وابستگی و ترتیب راه‌اندازی

`Registry::startup_order()` یک DFS تکراری (بدون بازگشت، با stack صریح) روی گراف
وابستگی مانیفست‌ها انجام می‌دهد:

1. برای هر پلاگین (به ترتیب `BTreeMap`، یعنی الفبایی) اگر هنوز علامت نخورده،
   شروع می‌کنیم.
2. `Inner::dependencies(plugin)` از `requires` هر سرویس، ارائه‌دهندهٔ منطبق را با
   `provider_for` پیدا می‌کند؛ اگر نباشد `UnresolvedDependency { plugin, service, required }`.
3. هر ارائه‌دهنده **پیش از** وابسته‌اش در ترتیب نهایی می‌آید (post-order).
4. اگر به گره‌ای برخوردیم که علامت `Visiting` دارد، چرخه است:
   `DependencyCycle { plugins }` با فهرست پلاگین‌های مسیر؛ سپس جلوی تکرار بی‌پایان
   گرفته می‌شود.
5. نتیجه `Vec<PluginId>` قطعی است.

`provider_for` وقتی چند پلاگین یک سرویس را در بازهٔ سازگار اعلام کنند، بالاترین
نسخه را انتخاب می‌کند و در تساوی نسخه، بزرگ‌ترین `PluginId` را (چون فهرست صعودی
مرتب و آخرین عضو برداشته می‌شود)؛ پس نتیجه قطعی است.

`host::boot(registry)`:
- `startup_order()` را می‌گیرد؛
- پلاگین‌های already-started (built-inها) را رد می‌کند؛
- برای هر پلاگین `load` و سپس `start` را زنجیره می‌کند؛
- اگر خطا داد، `registry.fail(&plugin, error.to_string())` می‌گذارد و **بقیه را
  ادامه می‌دهد**؛
- فهرست پلاگین‌هایی که واقعاً start شدند را برمی‌گرداند.

مثال واقعی از همین مخزن: `agent` و `store-woo` هر دو به `storage` نیاز دارند؛
`storage-jsonl` به `log` نیاز دارد. ترتیب شروع بنابراین `log-jsonl`،
`storage-jsonl` و بعد `agent` است. `store-woo` پس از `load` در `start` با
`ServiceMissing { name: "store" }` شکست می‌خورد چون مانیفستش `store` را اعلام
می‌کند ولی هنوز چیزی آن را provide نکرده است؛ در CLI به‌صورت
`failed` دیده می‌شود.

## ۹. آنچه host دارد

`crates/host` هم کتابخانه است و هم باینری `rust-ai-shop` (`src/main.rs`).

- `discover`، `register_all`، `boot`، `status_lines`، `services` و `events_json`
  در `lib.rs`.
- `builtin` در `builtin.rs`: دو پلاگین native درون‌ساز که **پیاده‌سازی واقعی‌اند،
  نه stub**:

| پلاگین | نام | نسخه | provides | requires | capabilityهای گرفته‌شده | تایپ سرویس |
|---|---|---|---|---|---|---|
| `log-jsonl` | JSONL log | `0.1.0` | `log = 1.0.0` | — | `Log` | `Log` |
| `storage-jsonl` | JSON storage | `0.1.0` | `storage = 1.0.0` | `log = ^1` | `Kv`، `Fs(data_dir)` | `Storage` |

`Log::write(level, message)` یک شیء JSON مثل `{"level":"info","message":"..."}`
را در `host.log.jsonl` اضافه می‌کند. `Storage` یک `BTreeMap<String, String>`
را در `storage.json` نگه می‌دارد و با نوشتن در `storage.json.tmp` و سپس rename،
فایل را اتمیک جایگزین می‌کند؛ متدهایش `get`، `set` و `remove` هستند.

`Builtins { log: Arc<Log>, storage: Arc<Storage> }` دسترسی خود host به همین
سرویس‌هاست. هر دو پلاگین تنها اگر قبلاً ثبت نشده باشند نصب می‌شوند
(`registry.plugin(&id).is_none()`)، و مسیر ویژه‌ای نسبت به پلاگین‌های بیرونی
ندارند.

CLI در `main.rs` گزینه‌های `--plugins` و `--data` (پیش‌فرض `./plugins` و
`./data`) و دستورهای `status`، `events`، `list`، `log`، `kv`، `installed`،
`enable ID`، `disable ID` و `update --from DIR` را دارد. `status`
و `events` پس از boot، وضعیت پلاگین‌ها و سرویس‌ها را چاپ می‌کنند؛ `events` در
پایان `registry.drain_events()` را به JSON line تبدیل می‌کند. `log` و `kv` مستقیماً
از built-inها می‌خوانند/می‌نویسند و موتور پلاگین را boot نمی‌کنند. `installed`،
`enable`، `disable` و `update` هم فقط پوشهٔ پلاگین‌ها را روی دیسک می‌خوانند و
نوشته و engine را boot نمی‌کنند.

### ۹.۱ چرخهٔ عمر روی دیسک (`ops.rs`)

- `plugin.toml` برای هر پلاگین **منبع حقیقت** است: id، نسخه، provides/requires و
  capabilityها از همان خوانده می‌شوند.
- `plugins.lock` (JSON، `PluginStateFile`) وضعیت اپراتور و نسخهٔ نصب‌شده را
  نگه می‌دارد: برای هر id یک `{ version, manifest_hash, enabled }` که
  `manifest_hash` همان SHA-256 هگز مانیفست نصب‌شده است. پلاگینی که در لاک نیست
  enabled فرض می‌شود. نوشتن لاک اتمیک است (`plugins.lock.tmp` + rename).
- `set_enabled(plugins_dir, &PluginId, bool) -> Result<bool>` فقط پرچم را
  عوض می‌کند و پوشهٔ پلاگین را دست نمی‌زند؛ خروجی می‌گوید آیا پرچم واقعاً عوض شد.
- `current_version` نسخهٔ `plugin.toml` را برمی‌گرداند (`None` اگر نصب نشده).
- `list_installed` پوشه‌های دارای `plugin.toml` را مرتب برمی‌گرداند:
  `InstalledPlugin { id, version, enabled, path }`.
- `update_from_dir(source, plugins_dir)`: اول سازگاری با وابسته‌های نصب‌شده را
  با همان قاعدهٔ kernel بررسی می‌کند (`HostError::UpdateRejected`)، بعد در
  `<id>.new` کپی می‌کند، پوشهٔ فعلی را به `<id>.previous-<version>` منتقل و
  جدید را rename می‌کند، نسخه/هش را در `plugins.lock` ثبت می‌کند و در پایان
  نسخهٔ قبلی را پاک می‌کند. اگر هر مرحله شکست بخورد، نسخهٔ قبلی برگردانده
  می‌شود. پرچم enabled در آپدیت حفظ می‌شود.

## ۱۰. رویدادها

`LifecycleEvent` با `#[serde(rename_all = "kebab-case", tag = "event")]`:

```text
registered
granted            (plugin, capability)
loaded
started
stopped
failed             (plugin, reason)
service-provided   (plugin, service, version)
```

kernel رویدادها را در یک صف نگه می‌دارد و `drain_events()` همه را یک‌جا برمی‌دارد
(صف خالی می‌شود). host آن‌ها را به لاگ و UI تحویل می‌دهد.

## ۱۱. مدل امنیت

طبق بخش ۵ نقشه راه:

- پلاگین‌ها WASM سندباکس‌شده با capability صریح: `log`، `kv`، `http(hosts)`،
  `fs(scope)` (فقط نوشتن)، `secrets`، `process(spawn با تأیید)`.
- **خواندن همیشه مجاز است، نوشتن نه:** ایجنت کل کد پروژه را می‌بیند (مثل هسته)،
  ولی `require_read` فقط محدودهٔ ریشهٔ پروژه را بررسی می‌کند (host ریشه را تعیین
  می‌کند، هیچ‌گاه کل دستگاه) و `require_fs` برای هر تغییر، `fs` را لازم دارد.
  بدون `fs` خواندن آزاد و نوشتن با خطای مجوز رد می‌شود.
- پلاگین native (Node/aether) فقط با مانیفست امضاشده و تأیید کاربر نصب می‌شود، نه
  هر فایل دلخواه.
- هسته هیچ کد پلاگینی را خودش اجرا نمی‌کند؛ تنها درِ ورود، host functionها هستند.
- مدل هرگز تأیید نمی‌دهد؛ تأیید به **hash آرگومان‌ها** گره خورده است (همان اصل
  اپ فعلی): کاربر دقیقاً همان عملیاتی را تأیید می‌کند که اجرا می‌شود.
- کلیدها فقط در Keystore اندروید (پوستهٔ Kotlin) هستند؛ هیچ کلیدی در Rust یا
  فایل‌های dep نمی‌ماند. این شامل consumer key/secret ووکامرس هم می‌شود. در Rust
  فقط trait `Secrets` دیده می‌شود.
- هر پلاگین مانیفست نسخه/هش/امضا دارد؛ به‌روزرسانی فقط با تطبیق امضا.
- **تأیید دو مرحله‌ای (فاز ۱۹):** نوشتن‌های `storage.put/delete`، `ui.apply/rollback`،
  همهٔ `plugin.install/uninstall/enable/disable/reload/rollback`،
  `package.core|ui|plugin.install`، `package.core|ui|plugin.rollback` و
  `package.channel`/`package.catalog`، `shell.run`، `http.download` و ابزارهای
  نوشتنی `tool-git` (`git.init/clone/add/commit/branch.create/branch.delete/
  branch.switch/fetch/pull/push`) از `approval_gate` عبور می‌کنند. توکن به
  «ابزار + آرگومان‌ها» bind می‌شود، ۶۰۰ ثانیه اعتبار دارد و یک‌بار مصرف می‌شود
  (جزئیات در بخش ۱۱ بالا).
- **پل سرویس fail-closed:** `tool_call` ایجنت از طریق `host_call_service` به ابزارهای
  پلاگین دسترسی دارد؛ اما `service_tool_requires_approval` برای نوشتن‌های حساس
  (storage write، `ui.apply/rollback`، مدیریت پلاگین، `fs.*` نوشتنی، `shell.run`،
  `http.download` و ابزارهای نوشتنی `git.*`) `ApprovalDenied` می‌دهد. این عملیات
  فقط از HTTP (`POST /call` با توکن، `/plugins/*`، `/packages/*`) انجام می‌شوند.
- **`plugin.invoke` فقط‌خواندنی:** ابزار عیب‌یابی/تست ابزار یا route؛ فقط ابزارهای
  غیرنوشتنی و routeهای غیرمدیریتی را اجرا می‌کند. نوشتن‌ها و routeهایی که به
  ابزار مدیریتی یا write برسند رد می‌شوند.
- **`logs.read` / `GET /logs`:** پلاگین `tool-logs` (نقش `logs`) لاگ
  `host.log.jsonl` را می‌خواند؛ `logs.read` روی پل سرویس و route
  `GET /logs` برای UI خواندنی است.

وضعیت فعلی (پایان فاز ۱۹): WASM runtime (فاز ۳) با ABI سازگار Extism روی wasmtime،
مدیریت core/ui/plugin از کاتالوگ v2 با تأیید و rollback، APK فقط پوستهٔ WebView
(`boot.html` + چهار فایل Kotlin + `libhost_android.so` + `libc++_shared.so`) و
بدون هیچ plugin/UI/core داخل آن است. `ui.screenshot` همچنان اختیاری/پیاده‌نشده
است. `sidecar` فقط در CLI دسکتاپ/سرور پشتیبانی می‌شود و در مسیر router/اندروید
رد می‌شود.

## ۱۲. نقشهٔ پلاگین‌های آینده

فقط ردیف‌هایی که منبع (مانیفست فعلی یا متن نقشه راه) دارند قطعی‌اند؛ بقیه
پیشنهادی است و در فاز خودش تعیین می‌شود. نام سرویس‌ها هنوز برای همه قطعی نیست.

| پلاگین | نقش | capabilityها | provides |
|---|---|---|---|
| `agent` | حلقهٔ نوبت، registry ابزار، تأیید، نشست | `log`، `kv`، `service:model` (فعلی: `plugins/agent/plugin.toml`) | نه؛ به `storage` و `model` نسخهٔ `^1` نیاز دارد و ابزارها در registry خودش دیده می‌شوند |
| `model-openai` | کلاینت مدل سازگار با OpenAI | `log`، `http:api.openai.com`، `secrets` | `model = 1.0.0` (در کد تعریف شد؛ ایجنت از این مسیر به مدل می‌رسد) |
| `tool-fs` | ابزار فایل محدود به workspace و routeهای `/files/*` | `fs:workspace`، `log` | `fs = 1.0.0`؛ ابزارهای `fs.list/read/content/stat/write/edit/search/mkdir/move/copy/delete/export/import` + routeها |
| `tool-shell` | اجرای shell با تأیید | `process`، `log` | `shell = 1.0.0`؛ ابزار `shell.run` در registry ایجنت |
| `tool-curl` | درخواست HTTP و دانلود در workspace از طریق `host_http` | `http:*`، `fs:workspace`، `log` | `http = 1.0.0`؛ ابزارهای `http.request/get/post/download/tools.list`؛ `http.download` با تأیید |
| `tool-git` | عملیات محلی git درون‌پردازشی با gix (بدون باینری بومی)؛ عملیات شبکه‌ای (clone/fetch/pull/push) از طریق `host_exec` روی CLI بومی git | `log`، `process`، `fs:workspace` | `git = 1.0.0`؛ ابزارهای خواندنی `status/diff/log/show/branch.list/remote.list` و نوشتنی `init/clone/add/commit/branch.create/branch.delete/branch.switch/fetch/pull/push`؛ نوشتن‌ها با تأیید |
| `tool-logs` | خواندن لاگ ساختاریافته | `log`، `fs` محدود | ابزار `logs.read` + route `GET /logs` |
| `tool-system` | وضعیت سیستم/منابع | `process` یا `fs` (پیشنهادی)، `log` | ابزار در registry ایجنت |
| `mcp` | کلاینت MCP | `http` به سرورهای MCP، `log` | ابزارهای MCP برای ایجنت |
| `store-woo` | ووکامرس: REST `wc/v3` | `log`، `kv`، `http:<دامنهٔ فروشگاه>`، `secrets` | `store` و ابزارهای ایجنت؛ نوشتن‌ها با تأیید |
| `zenproxy` | WASM بازنویسی zenproxy (nodejs-mobile حذف شد) | `http`، `secrets`، `log` | سرویس `model`؛ جایگزین `model-openai` |
| `aether` | باینری arm64 ثابت در APK (فاز ۲۱؛ SOCKS5 محلی) | supervisor در موتور native | سرویس proxy (فاز ۲۱) |
| `gateway-telegram` | درگاه پیام‌رسان | `http:api.telegram.org`، `secrets`، `log` | درگاه برای ایجنت (پیشنهادی) |
| `plugin` (سرویس) | مدیریت پلاگین و عیب‌یابی | `plugin.*` از طریق `call_service` | `plugin.list/install/uninstall/enable/disable/reload/rollback/invoke` |
| `ui` | ویرایش UI روی دیسک | `ui` | `ui.list/read/write/apply/rollback/status`؛ `apply/rollback` نیازمند تأیید هستند |

همچنین در نقشه راه این پلاگین‌های سیستمی آمده‌اند: `runtime-wasm` (سندباکس
wasmtime با ABI سازگار Extism و host functionهای `log`، `kv`، `http`،
`secrets`، `fs`، `storage`، `ui`، `clock`، `process`، `call_service`)،
`runtime-native` (sidecarهای native، فقط دسکتاپ/سرور)، `config` و
`storage-sqlite`. موتور WASM در `crates/wasm-engine` و glue میزبان در
`crates/host/src/runtime.rs` است؛ `sidecar.rs` فقط در CLI دسکتاپ/سرور
استفاده می‌شود و در مسیر router/اندروید پلاگین‌های `[sidecar]` رد می‌شوند.
`plugin.invoke` فقط خواندنی است (ابزار/route غیرنوشتنی) و routeهای مدیریتی یا
نوشتنی را رد می‌کند؛ نوشتن‌ها و اعمال UI فقط از HTTP با توکن تأیید می‌شوند.

### workspace و مدیریت فایل (فاز ۲۰)

- `crates/host/src/workspace.rs` تنها جای دسترسی فایل پلاگین `tool-fs` است. هر
  مسیر نسبی به ریشهٔ workspace حل می‌شود و `..`، مسیر مطلق، بک‌اسلش، NUL و
  symlinkهایی که به بیرون اشاره کنند رد می‌شوند؛ نوشتن با فایل موقت + rename
  اتمیک است و اندازهٔ فایل/فهرست/جست‌وجو سقف دارد.
- خواندن در workspace آزاد است؛ `write/edit/mkdir/move/copy/delete/import/export`
  به grant `fs:workspace` نیاز دارند. `write_tools` مانیفست `tool-fs` همین
  تغییردهنده‌ها را در گیت تأیید دومرحله‌ای `/call` و routeهای `/files/*` قرار
  می‌دهد و پل سرویس (`call_service`) آن‌ها را fail-closed رد می‌کند. نتیجهٔ هر
  تغییر در `host.log.jsonl` ثبت می‌شود.
- `fs.export` از طریق trait `ExportSink` به `AndroidExportSink` می‌رسد:
  `AndroidBridge.exportToDownloads(name, mime, bytes)` در API 29+ با
  `MediaStore.Downloads` و `RELATIVE_PATH=Download/rustaishop/` (بدون مجوز
  حافظه) و در API ≤28 با `WRITE_EXTERNAL_STORAGE` (فقط `maxSdkVersion=28`) و
  `Environment.DIRECTORY_DOWNLOADS` می‌نویسد. `MANAGE_EXTERNAL_STORAGE` وجود
  ندارد؛ نام فایل sanitize می‌شود. دسکتاپ/سرور بدون sink خطای روشن می‌دهند.
- `fs.import` فقط HTTPS و میزبان‌های allowlist (پیش‌فرض: `github.com` و
  میزبان‌های raw/release آن؛ قابل افزودن با `AISHOP_FS_IMPORT_HOSTS`) را
  می‌پذیرد. workspace اندروید `filesDir/workspace` و workspace دسکتاپ کنار
  دایرکتوری داده است.
- صفحهٔ «فایل‌ها» در `ui/app.js` فقط از `/files/*` استفاده می‌کند. تست‌های
  واحد workspace و runtime نوشته شده‌اند، اما تست Cargo/CI/دستگاه Android
  اجرا نشده است و SAF برای انتخاب پوشهٔ بیرونی پیاده نشده است (اختیاری).

### اجرای فرمان و HTTP (PATH C)

- `crates/exec-mgr` فقط بک‌اند `native` را ثبت می‌کند: `std::process::Command`
  با محدودیت زمان، سقف خروجی، کشتن گروه فرایند، سقف هم‌زمانی، سیاست فرمان مجاز،
  نشست و لاگ حسابرسی. `proot.rs`، `rootfs.rs`، `remote.rs` و مثال
  `rootfs_install` حذف شده‌اند؛ `AISHOP_EXEC_ROOTFS`، `AISHOP_EXEC_PROOT_*` و
  `AISHOP_EXEC_REMOTE_ENDPOINT` دیگر خوانده نمی‌شوند. فقط
  `AISHOP_EXEC_WORKSPACE` و `AISHOP_EXEC_BACKEND` (`native` یا `auto`) می‌مانند
  و نام‌های بازنشسته مثل `proot`/`remote` با `UnknownBackend` رد می‌شوند.
- روی اندروید `host-android::startServer` مدیر را با
  `ExecConfig::native_only(workspace_path)` می‌سازد و در صورت موفقیت به روتر
  می‌دهد؛ خطا فقط لاگ می‌شود و موتور WASM در نبود مدیر، `process` را
  fail-closed برمی‌دارد. `shell.run` هم در `write_tools` افزونهٔ `tool-shell`
  قرار دارد و هم در `service_tool_requires_approval`، پس از پل سرویس
  `ApprovalDenied` می‌گیرد و از `/call` توکن تأیید می‌خواهد. این اجرا روی
  اندروید در UID/SELinux خود برنامه و با toybox سیستم است، نه sandbox و نه
  rootfs؛ کامپایل هدف اندروید و تست دستگاه هنوز انجام نشده است.
- `plugins/tool-curl` یک پلاگین WASM است که `http = 1.0.0` را ارائه می‌دهد و
  فقط از `host_http` و (برای دانلود) `host_fs` استفاده می‌کند. پاسخ‌ها JSON با
  `status`، `headers` و `body`/`body_base64` هستند؛ `http.download` فقط پاسخ
  2xx را با `op: "write"` و `content_b64` در مسیر نسبی workspace ذخیره می‌کند و
  در `write_tools` قرار دارد. `tool-fs` تغییری نکرده است.
- `plugins/tool-git` یک پلاگین WASM است که `git = 1.0.0` را ارائه می‌دهد.
  عملیات محلی مخزن (`init`، `status`، `diff`، `log`، `show`، `branch.list`،
  `remote.list`، `add`، `commit`، `branch.create/delete/switch`) کاملاً
  درون‌پردازشی با کتابخانهٔ خالص `gix` (نسخهٔ پین‌شدهٔ `=0.87.1`) و روی
  فایل‌سیستم workspace (capability `fs:workspace`) انجام می‌شوند و به باینری
  `git` نیاز ندارند. فقط چهار عملیات شبکه‌ای `clone/fetch/pull/push` از
  `Context::exec("git", ...)`/`host_exec` با آرگومان‌های جدا (بدون shell) و
  `cwd = /workspace` استفاده می‌کنند و به `process` و باینری `git` میزبان
  وابسته‌اند. پیش از همهٔ دستورها به‌جز `git.init`/`git.clone` وجود `.git` در
  خود workspace بررسی می‌شود. ورودی‌ها (مسیر، branch/ref، revision، remote،
  URL کلون، پیام commit) در پلاگین اعتبارسنجی می‌شوند و URLهای محلی/`file://`/
  remote-helper رد می‌شوند. برای مسیرهای شبکه‌ای، ABI محیط را با
  `GIT_TERMINAL_PROMPT=0`، `GIT_PAGER=cat`، `PAGER=cat` و `GIT_EDITOR=true`
  تنظیم می‌کند؛ تایم‌اوت محلی ۱۲۰ ثانیه، شبکه‌ای ۶۰۰ ثانیه و سقف هر جریان
  خروجی ۲۵۶ KiB است (محدودیت‌های `exec-mgr` همچنان اعمال می‌شوند).
  ابزارهای خواندنی در `service_tool_requires_approval` آزادند و هر ابزار
  `git.*` دیگر fail-closed با `ApprovalDenied` رد می‌شود. `git.init/clone` از
  بررسی `.git` مستثنا هستند، اما خودشان در `write_tools` هستند. روی اندروید
  عملیات محلی بدون git کار می‌کنند، اما `clone/fetch/pull/push` همچنان به
  باینری `git` نیاز دارند. محدودیت‌های شناخته‌شدهٔ مسیر gix: هوک‌ها/filterها
  اجرا نمی‌شوند، `checkout` ساده است (submodule و فایل‌های حذف‌شده را کامل
  مدیریت نمی‌کند) و `git.diff` یک diff خطی ساده تولید می‌کند نه خروجی کامل
  مبدل git؛ merge/rebase و تاریخچهٔ reflog عمومی نیز پوشش داده نمی‌شوند.

## ۱۳. وضعیت فازها

فاز ۰ در این مخزن به این معنا پیاده شده است: workspace، `kernel` با registry و
تست‌های یکپارچه، `host` که مانیفست‌ها را کشف و built-inها را نصب می‌کند، و CLI.

از فاز ۲، این مخزن enable/disable بدون حذف و آپدیت درجا را دارد: عملیات kernel
با پرچم `enabled` و `replace_manifest` (بخش ۴)، و سمت دیسک آن در `host::ops`
با `plugin.toml` + `plugins.lock` (بخش ۹.۱) و دستورهای CLI. نصب از پوشه/فشرده/URL
با کنترل sha256، `history`/`rollback`، امضای مانیفست (`verify`) و `doctor` هم
آماده‌اند.

فاز ۳: `WasmRuntime` در `crates/host/src/runtime.rs` پیاده شده است — اکنون در
`crates/wasm-engine` با wasmtime و ABI سازگار Extism، پانزده host function،
نگاشت fuel/timeout/allowed_hosts و پلاگین نمونهٔ `hello-tool` که در CI
end-to-end اجرا و تست می‌شود.

فاز ۴: `SidecarRuntime` در `crates/host/src/sidecar.rs` پیاده شده است — پروتکل
JSON line، جدول `[sidecar]` در مانیفست (بخشی از بایت‌های امضاشده)، health check،
تایم‌اوت و kill فرآیند، لاگ stderr و دستور `sidecar run` در CLI.

فاز ۵: `config` (کریت مستقل `crates/config` با `load`/`load_or_default` و فلگ
`--config` در CLI)، trait `Secrets` در `plugin-sdk` (با `Env`/`Memory`/`Unavailable`)
و `plugins/storage-sqlite`. از فاز ۱۸ انتخاب backend فقط برای سازگاری config
مانده است (`sqlite` پیش‌فرض، `jsonl` نام قدیمی): هر دو مقدار به فروشگاه native
`<data_dir>/shop.db` می‌رسند، `shop.db` یک‌بار داده‌های قدیمی را import می‌کند و
پلاگین کشف‌شده‌ای که هنوز `storage` را ارائه می‌دهد skip می‌شود. ابزارهای میزبان
`storage.get|list|put|delete` از طریق هسته برای نوشتن/حذف تأیید می‌گیرند و
سرویس native در `host_storage` با capability `storage`/`kv` در دسترس
پلاگین‌های WASM است.

فاز ۶ (بخش نرم‌افزاری): `model-openai` (کلاینت WASM که `model.chat` را از طریق
`host_secret` و `host_http` اجرا می‌کند و سرویس `model = 1.0.0` را ارائه
می‌دهد)، **پل سرویس** (capability جدید `service:<name>` + host function
هشتم `host_call_service` + `ServiceBridge` در host که providerهای نصب‌شده را
قبل از `boot` بالا می‌آورد؛ boot بدون منتشر شدن سرویس، پلاگین provider را
`ServiceMissing` می‌کند)، دستور `call ID --tool NAME [--input JSON]`، و پلاگین
`agent` (حلقهٔ نوبت: پیشنهاد registry ابزار به مدل، اجرای `tool_calls`،
بازخورد `role: "tool"` و نشست پایدار در `kv` با کلید `agent:session:<id>`).
هر خطا در slot خطا با پیام داخلی‌اش می‌نشیند تا پیشوند «host function» در
لایه‌ها انباشته نشود.

فازهای ۱۴ تا ۱۹ (دورهٔ فعلی): core از فاز ۱۶ به‌صورت WASM قابل‌به‌روزرسانی با
A/B و boot probe (`/live`) پیاده شده و host فقط wasmtime + host functionها +
JNI را نگه می‌دارد. کاتالوگ v2 با کانال‌های stable/dev، مدیر بسته
(`GET /packages`، `POST /packages/{id}/install|rollback|channel`) و نصب
core/ui/plugin از کاتالوگ پیاده شده‌اند. UI روی دیسک با `ui.apply/rollback` و
`uiReady` watchdog، پلاگین `ui` و UI قابل‌ویرایش پیاده شده‌اند. در فاز ۱۹
ماتریس تأیید از طریق `service_tool_requires_approval` و fail-closed شدن پل
سرویس اعمال شد، `plugin.rollback`/`plugin.invoke` اضافه شدند، `logs.read` و
`GET /logs` فعال شدند، `plugin.invoke` فقط‌خواندنی شد، rollback خودکار core/UI
آزمایش شد و APK به پوستهٔ WebView بدون plugin/ui/core کاهش یافت. در فاز ۲۰
پلاگین `tool-fs` به ابزارهای کامل فایل روی workspace محدود گسترش یافت، صفحهٔ
«فایل‌ها» اضافه شد و export اندروید از طریق JNI/MediaStore پیاده شد. تست‌های
end-to-end (UI edit/apply/rollback، core خراب + برگشت، پلاگین خراب + failed +
حذف/rollback) در `crates/host/src/serve.rs` هستند. `ui.screenshot` پیاده نشده و
اختیاری باقی مانده است.

مرزهای باقی‌مانده (از نقشه راه): فاز ۱۲ `gateway-telegram`، فاز ۱۳ `apps/server`
و فاز ۲۱ Aether (باینری ثابت arm64).
