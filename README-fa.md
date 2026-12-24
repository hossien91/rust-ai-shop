# Rust AI Shop

بازنویسی هستهٔ اپلیکیشن «مدیر فروشگاه هوش مصنوعی» در Rust. اپ مرجع
`leverpol9797/ai-shop-manager` است (اندروید، Kotlin/Compose، ۸ ماژول Gradle) و این
مخزن فقط بازنویسی آن است.

ایدهٔ اصلی: **هسته فقط یک رجیستری است.** ایجنت، کلاینت مدل، ابزارها، ووکامرس،
MCP، درگاه‌ها، zenproxy و aether همه پلاگین‌اند؛ می‌توان آن‌ها را بدون بیلد مجدد
اپ نصب، حذف، آپدیت یا عیب‌یابی کرد.

> طراحی کامل در [ROADMAP-fa.md](ROADMAP-fa.md) آمده است (فارسی).
> معماری دقیق‌تر و قواعد داخلی در [docs/ARCHITECTURE-fa.md](docs/ARCHITECTURE-fa.md)
> توضیح داده شده است.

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
│   └── host/                بوت، کشف مانیفست، پلاگین‌های درون‌ساز، CLI
├── plugins/
│   ├── agent/               حلقهٔ ایجنت: turn، registry ابزار، نشست (فاز ۶)
│   ├── model-openai/        کلاینت مدل OpenAI به‌صورت WASM (فاز ۶)
│   ├── store-woo/plugin.toml
│   ├── hello-tool/         پلاگین نمونهٔ WASM (هدف wasm32-wasip1)
│   └── storage-sqlite/     ذخیره‌سازی SQLite به‌صورت sidecar (پلاگین فاز ۵)
└── data/                    دادهٔ اجرا (host.log.jsonl، storage.json)
```

`host` باینری `rust-ai-shop` را می‌سازد. `kernel` و `host` هر دو
`#![forbid(unsafe_code)]` دارند.

دو runtime پلاگین — WASM روی extism (`crates/host/src/runtime.rs`، فاز ۳) و
sidecarهای فرآیند جدا (`crates/host/src/sidecar.rs`، فاز ۴) — همراه با نصب، امضای
مانیفست و rollback در `host` پیاده شده‌اند. پلاگین‌های `model-openai` و `agent`
(فاز ۶) هم ساخته شده‌اند و از طریق **پل سرویس** (`host_call_service`) به هم
وصل می‌شوند. ساختارهای آیندهٔ نقشه راه
(`host-android` برای JNI، `apps/android` برای پوستهٔ Kotlin/Compose،
`apps/server` برای VPS، و پلاگین‌های
`mcp`، `zenproxy`، `aether`، `gateway-telegram` و ...) هنوز در این مخزن ساخته
نشده‌اند.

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
cargo run -p host -- log
cargo run -p host -- kv set shop.example.com ok
cargo run -p host -- kv get shop.example.com
cargo run -p host -- kv del shop.example.com
```

گزینه‌ها (پیش از دستور یا بعد از آن پذیرفته می‌شوند):

```text
--plugins DIR   پوشهٔ پلاگین‌ها، پیش‌فرض ./plugins
--data DIR      پوشهٔ داده، پیش‌فرض ./data
```

دستورها:

| دستور | کار |
|---|---|
| `status` | پلاگین‌های درون‌ساز را نصب می‌کند، مانیفست‌ها را کشف و پلاگین‌ها را در ترتیب وابستگی بالا می‌آورد، سپس وضعیت هر پلاگین و سرویس‌ها را چاپ می‌کند (دستور پیش‌فرض). |
| `events` | همان `status`، و در پایان رویدادهای چرخهٔ عمر را به‌صورت JSON line چاپ می‌کند. |
| `list` | فقط مانیفست‌های کشف‌شده را با شناسه، نسخه و مسیر پوشه چاپ می‌کند. |
| `log` | محتوای لاگ JSONL درون‌ساز (`data/host.log.jsonl`) را چاپ می‌کند. |
| `kv get KEY` | مقدار یک کلید را چاپ می‌کند (اگر نباشد با خطا خارج می‌شود). |
| `kv set KEY VALUE` | کلید را در `storage.json` می‌نویسد و یک خط در لاگ ثبت می‌کند. |
| `kv del KEY` | کلید را حذف می‌کند و یک خط در لاگ ثبت می‌کند. |
| `sidecar run ID` | مانیفست (امضاشدهٔ) یک پلاگین sidecar را راستی‌آزمایی می‌کند، فرآیند را بالا می‌آورد، سلامت آن را می‌سنجد، در صورت `--tool` یک ابزار را صدا می‌زند و سپس آن را متوقف می‌کند. |

`status` برای هر پلاگین یک خط با شناسه، وضعیت، نسخه، `provides` و `requires`
چاپ می‌کند و بعد سرویس‌های منتشرشده را. خروجی نمونه با همین مخزن:

```text
agent started    v0.1.0 provides=[] requires=[storage]
log-jsonl started    v0.1.0 provides=[log] requires=[]
storage-jsonl started    v0.1.0 provides=[storage] requires=[log]
store-woo failed     v0.1.0 provides=[store] requires=[storage]
service log              v1.0.0  <- log-jsonl
service storage          v1.0.0  <- storage-jsonl
started 1 plugin(s); data in <data-dir>
```

`store-woo` در حال حاضر `failed` می‌شود، چون در مانیفست خود سرویس `store` را
اعلام می‌کند ولی هنوز چیزی آن را provide نمی‌کند؛ کلاینت واقعی ووکامرس کار فاز
۹ است. `agent` هم فقط مانیفست است و شروع می‌شود چون وابستگی `storage` آن برآورده
است.

## آنچه اکنون پیاده شده است

**در `kernel`:**

- `Registry` با تمام چرخهٔ عمر: `register`، `unregister`، `grant`، `load`،
  `start`، `stop`، `fail`، `provide`، `require`، `service`، `plugin`، `plugins`،
  `startup_order` و `drain_events`.
- اعتبارسنجی `PluginId` (حروف کوچک ASCII، رقم، `-`، `_`، `.`؛ حداکثر ۶۴ نویسه؛
  شروع با حرف یا رقم).
- `Manifest` با `id`، `name`، `version`، `provides`، `requires` و `capabilities`؛
  خواندن TOML در `host` انجام می‌شود، نه در kernel.
- capabilityهای `log`، `kv`، `http:host1,host2`، `fs:root`، `secrets` و `process`
  به‌صورت `Capability` با parse و display سازگار با رشته‌های مانیفست.
- حل وابستگی از روی مانیفست‌ها، تشخیص ارائه‌دهنده بر اساس نام + بازهٔ نسخه +
  اولویت نسخهٔ بالاتر، و ترتیب راه‌اندازی با تشخیص چرخه.
- رویدادهای `LifecycleEvent`: `Registered`، `Granted`، `Loaded`، `Started`،
  `Stopped`، `Failed` و `ServiceProvided`.
- تست‌های یکپارچهٔ `crates/kernel/tests/registry.rs` که همهٔ این رفتارها را
  پوشش می‌دهند و با `cargo test --workspace` سبز هستند.

**در `host`:**

- کشف پوشه‌های پلاگین از روی `plugin.toml` (فایل ثابت `MANIFEST_FILE`)، مرتب‌شده
  بر اساس شناسه.
- ثبت همهٔ مانیفست‌ها و بالا آوردن آن‌ها در ترتیب وابستگی؛ پلاگینی که خطا بدهد
  `failed` می‌شود و بقیه را متوقف نمی‌کند.
- CLI فوق و چاپ وضعیت/سرویس‌ها/رویدادها.
- دو پلاگین درون‌ساز واقعی (نه stub) در `host::builtin`:
  - `log-jsonl` با نام «JSONL log»: سرویس `log` نسخهٔ `1.0.0`، capability
    `Capability::Log`؛ هر فراخوانی یک شیء JSON در `host.log.jsonl` اضافه می‌کند.
  - `storage-jsonl` با نام «JSON storage»: سرویس `storage` نسخهٔ `1.0.0`،
    capabilityهای `Capability::Kv` و `Capability::Fs` محدود به پوشهٔ داده،
    وابستگی `log` نسخهٔ `^1`؛ نگاشت کلید-مقدار را در `storage.json` نگه می‌دارد
    و فایل را اتمیک (نوشتن در `.json.tmp` و سپس rename) جایگزین می‌کند.

این دو built-in هم مثل هر پلاگین دیگری با `Manifest` در همان `Registry` ثبت،
grant، load، provide و start می‌شوند؛ مسیر ویژه‌ای ندارند.

**فازهای ۱ تا ۶:**

- **فاز ۱ — kernel نهایی:** نسخه‌بندی، حل وابستگی، capability، رویدادهای چرخهٔ
  عمر و تست معماری در CI.
- **فاز ۲ — host کامل:** نصب از پوشه/فشرده/URL با کنترل sha256، enable/disable،
  آپدیت درجا با backup، `history`/`rollback`، امضای ed25519 مانیفست (`verify`)،
  `doctor` و ابزار `tool-fs` (خواندن آزاد داخل ریشهٔ پروژه، نوشتن فقط با
  capability `fs` و تأیید متصل به hash).
- **فاز ۳ — `WasmRuntime`** روی extism/wasmtime (`crates/host/src/runtime.rs`):
  هر ۸ host function، نگاشت fuel/timeout/allowed_hosts و پلاگین نمونهٔ
  `hello-tool` که در CI end-to-end تست می‌شود.
- **فاز ۴ — `SidecarRuntime`** (`crates/host/src/sidecar.rs`): پلاگین‌هایی که
  فرآیند جداگانه‌اند (node، aether، ...) با جدول `[sidecar]` در مانیفست
  امضاشده؛ پروتکل JSON line، health check، تایم‌اوت و kill، لاگ stderr و
  دستور `sidecar run` در CLI. پلاگین نمونه: باینری `sidecar-echo`.
- **فاز ۵ — config، secrets و storage-sidecar:** کریت مستقل `crates/config`
  (پیکربندی typed با `load_or_default` و فلگ `--config`، بدون بازبیلد host)،
  trait `Secrets` در `plugin-sdk` (`Env`/`Memory`/`Unavailable`)، و
  `plugins/storage-sqlite` که هنگام انتخاب `backend = "sqlite"` در
  `config.toml` به‌صورت sidecar spawn می‌شود و سرویس `storage` را ارائه
  می‌کند؛ `kv` هم از همان مسیر می‌گذرد و داده بین فرآیندها پایدار می‌ماند.
- **فاز ۶ — مدل، ایجنت و پل سرویس:** `model-openai` (کلاینت WASM که کلید را
  از `host_secret` و درخواست را از `host_http` می‌گذراند و تایپ‌هایش
  الگوبرداری از `async-openai` است)، **پل سرویس** با capability جدید
  `service:<name>` و host function هشتم `host_call_service` که پلاگین‌ها را
  به providerهای نصب‌شده وصل می‌کند (`model-openai` سرویس `model = 1.0.0` را
  ارائه می‌دهد)، دستور جدید `call ID --tool NAME [--input JSON]` در CLI، و
  پلاگین `agent` با حلقهٔ نوبت، registry ابزار (`memory.set`/`memory.get`) و
  نشست پایدار در `kv`. اتصال `host-android` (JNI و Keystore) هنوز مانده است.

## پلاگین‌ها

هر پلاگین یک پوشه با فایل `plugin.toml` است. نمونهٔ فعلی:

```toml
id = "store-woo"
name = "WooCommerce store"
version = "0.1.0"
capabilities = ["log", "kv", "http:shop.example.com", "secrets"]

[provides]
store = "1.0.0"

[requires]
storage = "^1"
```

پلاگین `agent` (فاز ۶) capabilityهای `log`، `kv` و `service:model` را می‌خواهد
و به `storage` و `model` نسخهٔ `^1` نیاز دارد؛ با دستور
`rust-ai-shop call agent --tool agent.run --input '{"task":"..."}'` اجرا
می‌شود. `model-openai` هم سرویس `model = 1.0.0` را ارائه می‌کند تا ایجنت از
پل سرویس به آن برسد، نه به شناسهٔ پلاگین. نمونهٔ `store-woo` هنوز فقط
مانیفست است؛ رفتار واقعی ووکامرس در فاز ۹ می‌آید.

## چه چیزی هنوز نیست

- جریان تأیید (approval) در ایجنت؛
- ابزارهای `tool-shell`، `tool-logs` و `tool-system` (`tool-fs` آماده است)؛
- کلاینت MCP؛
- کلاینت واقعی ووکامرس در `store-woo`؛
- sidecarهای واقعی `zenproxy` و `aether` و `gateway-telegram`؛
- `host-android` (JNI)، `apps/android` و `apps/server`؛

## بعد چه می‌آید

خلاصهٔ فازهای [ROADMAP-fa.md](ROADMAP-fa.md):

| فاز | موضوع |
|---|---|
| ۰ | ✅ Scaffold: workspace، `kernel`، `host` که یک مانیفست داخلی را ثبت می‌کند، CI |
| ۱ | ✅ تکمیل `kernel`: نسخه‌بندی، حل وابستگی، capability، رویدادها، تست معماری |
| ۲ | ✅ `host`: loader، مانیفست TOML، نصب از پوشه/URL، enable/disable، rollback، لاگ |
| ۳ | ✅ `runtime-wasm` (extism) + host functionهای لاگ/kv/http محدود + پلاگین نمونه |
| ۴ | ✅ `runtime-native`: مدیریت sidecar با مانیفست امضاشده |
| ۵ | ✅ `config` + `storage-sqlite` + trait `Secrets` متصل به Keystore |
| ۶ | `model-openai` + `agent` + `host-android` (JNI) |
| ۷ | `tool-fs`، `tool-shell`، `tool-logs`، `tool-system` |
| ۸ | `mcp` |
| ۹ | `store-woo` واقعی: REST `wc/v3`، ابزارها، اعتبارنامه از Keystore، تأیید نوشتن |
| ۱۰ | `zenproxy` (بازنویسی WASM در Rust؛ nodejs-mobile حذف شد) |
| ۱۱ | `aether` (باینری arm64) |
| ۱۲ | `gateway-telegram` |
| ۱۳ | `apps/server` روی VPS اوبونتو |

## مجوز

Apache-2.0 (طبق فیلد `license` در `Cargo.toml`).
