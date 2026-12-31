# فاز ۶ — `model-openai`، پل سرویس و `agent`

این سند کار انجام‌شدهٔ فاز ۶ را ثبت می‌کند: کلاینت مدل، پلی که پلاگین‌ها را
به هم وصل می‌کند، دستور اجرای ابزار، و حلقهٔ ایجنت. بخش `host-android`
(JNI و Keystore) در `crates/host-android` ساخته شد؛ فقط اجرای نوبت واقعی
روی دستگاه/شبیه‌ساز (پذیرش نهایی فاز) مانده است.

## ۱. تصمیم‌ها

| تصمیم | انتخاب | چرا |
|---|---|---|
| معماری `model-openai` | پلاگین **WASM نازک**؛ تایپ‌ها الگوبرداری از `async-openai`؛ transport از `host_http` و کلید از `host_secret` | پلاگین بدون crate شبکه می‌ماند (اصلاح ادعای اولیهٔ `reqwest` که فقط برای لایه‌های native درست بود) و روی Android هم یکسان اجرا می‌شود |
| حلقهٔ ایجنت | حلقهٔ **سبک خودمان** با دو الگو: mobius (کوچک و embedded) برای حلقه و chidori (ثبت/ازسرگیری) برای نشست | `rig` قبل از ۱٫۰ API می‌شکند و فقط مرجع است؛ دو کتابخانهٔ ایجنت موجود با هم ناسازگارند و فلسفهٔ «کوچک + resumable» از هر دو گرفته شد |
| ارتباط ایجنت با مدل | **پل سرویس**: ایجنت `service:model` را صدا می‌زند، نه `model-openai` را | جایگزینی provider (مثلاً anthropic بعداً) بدون هیچ تغییری در ایجنت؛ نام نقش است، نه شناسهٔ پلاگین |
| ABI | هشتمین host function: `host_call_service` با قرارداد همیشگی `(in, out, cap)` | یکنواختی با `host_kv_get`/`host_secret`؛ gate روی capability در همان سطح بقیه |
| محل اجرای providerها | providerهای WASM **قبل از `boot`** بالا می‌آیند | `boot` پلاگینی که سرویسش منتشر نشده را `ServiceMissing` می‌کند؛ دقیقاً همان دلیلی که sidecarها اول spawn می‌شوند |
| پیام خطا | slot خطا = پیام **داخلی** خطا، نه `Display` کامل | پیشوند `host function \`x\` failed:` در لایه‌ها انباشته نمی‌شد (در smoke test دیده شد و اصلاح شد) |
| `nodejs-mobile` | حذف؛ zenproxy بازنویسی WASM | در همین فاز تصمیم‌گیری و در نقشه راه فاز ۱۰ اعمال شد |

## ۲. اجزای اجراشده

### کلاینت HTTP واقعی (`crates/host/src/runtime.rs`)
- `BuiltinsServices::http` به‌جای خطای «http client is not configured»: یک
  `ureq::Agent` مشترک (`OnceLock`) با timeout سراسری ۱۲۰ ثانیه، timeout
  اتصال ۱۰ ثانیه و سقف بدنهٔ ۸ مگابایت.
- `http_status_as_error(false)`: خطاهای 4xx/5xx به‌صورت **داده** به پلاگین
  می‌رسند (بدنهٔ JSON خطای OpenAI باید قابل رندر باشد).
- gate روی capability `http:<host>` همچنان بالاتر در `host_http_impl` است؛
  لایهٔ transport فقط اجرا می‌کند.

### اصلاح ABI کلاینت مدل (توسط CI کشف شد)
- تست e2e در CI شکست خورد: `abi.rs` فقط `host_log` را import کرده بود و
  `secret()`/`http()` همیشه «does not import this host function» می‌دادند؛
  تست‌های native این را نمی‌دیدند (با `RecordingContext` بودند) و تست محلی
  skip شده بود.
- راه‌حل: import واقعی `host_secret` و `host_http`، helper مهمان `host_pair`
  (retry با ظرفیت، خواندن `error_get` برای پیام علت)، و `Memory` آزادشدنی.

### پل سرویس
- **kernel**: `Capability::Service(String)` با خطای `service:<name>`.
- **plugin-sdk**: `allows_service`، گارد `Context::require_service`،
  `Context::call_service` (پیش‌فرض: رد)، `RuntimeServices::call_service`
  (پیش‌فرض: رد)، trait جدید `ToolService`، و `host_call_service` در فهرست
  `IMPORTS` (۸ مورد).
- **host**: `ServiceBridge` (نگاشت نام سرویس → provider؛ قفل قبل از اجرای
  provider آزاد می‌شود تا درخواست مدل بقیه را نگه ندارد)، `WasmToolService`
  (instance پشت mutex)، `host_call_service_impl` با gate قبل از پل، و
  `spawn_wasm_providers` که providerها را قبل از boot منتشر می‌کند.
- **CLI**: دستور جدید `call ID --tool NAME [--input JSON]` — sidecarها و
  providerها را بالا می‌آورد، boot می‌کند، ابزار را اجرا و خروجی را چاپ
  می‌کند. ماژول WASM از `plugin.wasm` یا مسیر target خوانده می‌شود.

### `plugins/model-openai`
- `[provides] model = "1.0.0"` (در plugin.toml و manifest).
- فیلد `tools` در درخواست (عبور عینی از wire) و `tool_call_id`/`tool_calls`
  روی `ChatMessage` — شکل کامل turn ابزاری OpenAI.

### `plugins/agent`
- `agent.run`: ورودی `{task, session_id?, max_steps?, model?}` (پیش‌فرض ۸،
  محدود ۱..=۳۲؛ `model` اختیاری در هر دور به `model.chat` فرستاده می‌شود)؛
  خروجی `{session_id, answer, stopped: done|max_steps, steps}` با لاگ کامل هر
  گام.
- registry ابزار نسخهٔ ۱: `memory_set`/`memory_get` روی `kv` با فضای نام
  `agent:mem:<session>:<key>`؛ ابزار ناشناخته و آرگومان خراب به نتیجهٔ خطایی
  تبدیل می‌شوند تا یک تماس خراب کل حلقه را نکشد.
- نشست: بعد از هر نوبت در `agent:session:<id>` ذخیره می‌شود؛ اجرای بعدی از
  همان‌جا ادامه می‌دهد (الگوی chidori در یک حلقهٔ کوچک).
- `abi.rs` از الگوی model-openai پیروی می‌کند: `host_pair` روی `host_kv_get`
  و `host_call_service`، `host_kv_set` بدون out-pair، و خواندن slot خطا.

## ۳. تست‌ها

| مجموعه | تعداد | چه چیزی را اثبات می‌کند |
|---|---|---|
| `host` (lib) | ۱۳ | سه مهمان WAT برای پل (رد بدون capability، خطای تایپ‌شده بدون provider، عبور با provider ضبط‌کننده)، e2e مدل (secret → header → POST → پاسخ parseشده)، e2e ایجنت (دو نوبت با ابزار، نشست در kv، جفت‌شدن `tool_call_id`) |
| `host` (cli) | ۱۵ | `call` با `hello_tool.wasm`، `status` با انتشار `service model <- model-openai` بدون هیچ `failed`، خطای واضح بدون ماژول |
| `host` (http_client) | ۳ | رفت‌وبرگشت کامل روی loopback، 4xx به‌عنوان داده، خطای تایپ‌شده برای مقصد قابل‌دسترسی‌نباشدن — بدون اینترنت |
| `agent` | ۱۳ | پاسخ مستقیم، چرخهٔ ابزار، ابزار ناشناخته، بودجهٔ نوبت، ادامهٔ نشست، انتشار خطا، هویت مانیفست و تطابق plugin.toml |
| `model-openai` | ۱۵ | عبور `tools` و پیام‌های ابزاری، 401، نبودِ secret، تطابق مانیفست |
| `kernel` + `plugin-sdk` | ۵۰ | رفت‌وبرگشت `service:<name>` و قواعد تطبیق |

در CI: `fmt`، `clippy -D warnings`، ساخت هر چهار WASM (`hello-tool`،
`model-openai`، `agent`)، `cargo test --workspace`، و گارد kernel.

## ۴. پذیرش

- زنجیرهٔ کامل بدون شبکه: `call model-openai --tool model.chat` تا خطای
  «secrets source» با **یک** پیشوند در هر لایه پایین می‌آید (smoke test).
- `status` روی پوشهٔ پلاگین‌ها: provider بالا می‌آید، `service model <-
  model-openai` چاپ می‌شود و هیچ پلاگینی `failed` نیست.
- هر push محتوایی سبز بوده است؛ دو اجرای CI که به‌خاطر push زودهنگامِ step
  ساخت `plugins/agent` محکوم به شکست بودند cancel شدند تا main ردِ قرمز
  نداشته باشد.

## ۵. باقی‌ماندهٔ فاز ۶ و بعد

- **`host-android`**: پل JNI (`crates/host-android`، cdylib با `JNI_OnLoad` و
  `KeystoreSecrets` روی قرارداد `KeystoreBridge.readSecret`) و
  `SecretsSource::Keystore` در config ساخته شد؛ سیم‌کشی دسکتاپ fail-closed
  است و منبع واقعی از پوستهٔ Kotlin می‌آید. مانده: پوستهٔ Kotlin واقعی و
  اجرای نوبت واقعی روی شبیه‌ساز/دستگاه (پذیرش نهایی فاز ۶) — این بخش نیازمند
  دستگاه است و در CI با cross-compile تا `aarch64-linux-android` تأیید می‌شود.
- جریان تأیید (approval) در حلقهٔ ایجنت — registry ابزار فعلاً فیلدی برای
  آن ندارد.
- ابزارهای فاز ۷ (`tool-fs`/`tool-shell`/`tool-logs`/`tool-system`) که به
  registry ایجنت وصل شوند؛ برای آن روز به `host_list_services`/`host_list_tools`
  یا مسیر `provides` فکر خواهد شد.
