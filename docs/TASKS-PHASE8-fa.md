# فاز ۸ — پلاگین `mcp` (کلاینت Model Context Protocol)

این سند کار انجام‌شدهٔ فاز ۸ را ثبت می‌کند: پلاگین WASM `mcp` که به یک
سرور MCP از طریق **Streamable HTTP** وصل می‌شود، ابزارهای سرور را فهرست
می‌کند و فراخوانی می‌کند — بدون tokio، بدون crate شبکه، فقط با
`Context::http` همان‌طور که `model-openai` کار می‌کند.

## ۱. تصمیم‌ها

| تصمیم | انتخاب | چرا |
|---|---|---|
| روش پیاده‌سازی پروتکل | **JSON-RPC دستی روی `Context::http`** (حدود ۴۰۰ خط) به‌جای SDK رسمی `rmcp` | `rmcp` رسمی و کامل است ولی به `tokio`+`reqwest` وابسته است و روی `wasm32-wasip1` کامپایل **نمی‌شود**؛ فقط در sidecar native (باینری per-arch و ریسک `exec` روی اندروید) می‌نشیند. همان الگوی `model-openai` (HTTP بدون `reqwest`) اینجا هم جواب می‌دهد. |
| ابزارها | سه ابزار: `mcp.connect`، `mcp.tools.list`، `mcp.tools.call` | معیار پذیرش فاز: «اتصال به یک سرور MCP و فراخوانی ابزار»؛ `provides = mcp` تا سایر پلاگین‌ها از طریق پل سرویس هم بتوانند صدا بزنند |
| capability هاست | `http:<host>` **داینامیک**؛ کاربر هاست را در `plugin.toml` ویرایش می‌کند (الگوی `store-woo`) | «مانیفست همان تصمیم capability است» (تصمیم فاز ۲)؛ مهمان لیست استاتیک نگه نمی‌دارد و بررسی قطعی را به `host_require` می‌سپارد تا اگر کاربر هاست را عوض کرد، مهمان با لیست کهنه رد نکند |
| ذخیرهٔ نشست | کلید kv `mcp:session` با JSON شامل `url`، `session_id`، `protocol_version` | اتصال بین فراخوانی‌ها می‌ماند؛ بدون حالت در حافظهٔ مهمان، پلاگین بعد از هر `call` از نو ساخته می‌شود |
| پاسخ سرور | پارس هر دو حالت `application/json` و `text/event-stream` (SSE با خط‌های `data:`) | سرورهای stateless پاسخ JSON می‌دهند و سرورهای stateful جریان SSE؛ هر دو در spec مجازند |
| پروتکل نسخه | پیشنهاد `2025-11-25` و پذیرش هر نسخه‌ای که سرور جواب دهد | سازگاری عقب‌رو با سرورهای قدیمی‌تر و جدیدتر (مذاکره در `initialize`) |
| خطا | خطای JSON-RPC سرور به `PluginError::Host` با کد و پیام تبدیل می‌شود (`json_rpc_result`) | مدل باید **علت** ردشدن سرور را ببیند، نه یک شیء بی‌هویت |

## ۲. اجزای اجراشده

### پلاگین (`plugins/mcp/`)

- **`plugin.toml`**: `capabilities = ["log", "kv", "http:mcp.example.com"]`،
  `provides = mcp = 1.0.0`، `requires = storage = ^1`. کاربر قبل از نصب
  `http:` را به هاست واقعی سرور خود تغییر می‌دهد.
- **`src/lib.rs`** (منطق خالص، تست‌پذیر native):
  - `perform_initialize`: POST `initialize` (با `protocolVersion`,
    `capabilities` خالی، `clientInfo`) → پارس `protocolVersion` → POST
    `notifications/initialized` (بدون `id`) → ذخیرهٔ نشست در kv.
  - `send_http_request`: گارد `require_http` + POST با هدرهای
    `Content-Type`/`Accept` و `Mcp-Session-Id` در صورت وجود.
  - `parse_mcp_response`: تفکیک JSON در مقابل SSE (خطوط `data:`، تطبیق
    `id` درخواست، اولویت با پاسخ هم‌شناسه).
  - `json_rpc_result`: بازکردن پوشش JSON-RPC — `error` به
    `PluginError::Host{code, message}` و `result` به فراخواننده.
  - `list_tools` با حفظ `nextCursor` و `call_tool` که `CallToolResult`
    را دست‌نخورده برمی‌گرداند.
- **`src/abi.rs`** (فقط `wasm32`): پنج export چرخهٔ عمر
  (`plugin_manifest/load/start/stop/call`)، import های
  `host_log`/`host_kv_get`/`host_kv_set`/`host_http`/`host_require` و
  helper های `host_pair` (retry با ظرفیت) و `host_error_message`
  (پیام از slot خطای Extism). `http` ابتدا `host_require("http:<host>")`
  را برای fail-fast صدا می‌زند، سپس payload (با `body_base64`) را به
  `host_http` می‌سپارد که gate قطعی را انجام می‌دهد.

### CI

- مرحلهٔ `Build WASM plugins` شامل `plugins/mcp` شد.
- `.gitignore` پلاگین (جلوگیری از ورود `target/` به ریپو — در کامیت
  اولیه اشتباه رفت و با `git rm --cached` و `--amend` اصلاح شد).

### ROADMAP

- سطر فاز ۸ به 🔶 و بند وضعیت سند به‌روز شد (کد و CI سبز؛ اتصال به
  سرور واقعی مانده).

## ۳. تست‌ها

| تست | چه چیزی را اثبات می‌کند |
|---|---|
| `plugin_toml_matches_the_manifest` | تطابق id/nام/نسخه/capabilityها/provides بین `plugin.toml` و `Manifest` کد |
| `connect_stores_session_in_kv` | نوشتن و خواندن نشست از kv؛ `is_connected` بعد از نوشتن درست است |
| `list_tools_returns_tools_after_connect` | فراخوانی `mcp.tools.list` بعد از اتصال → ابزارها از پاسخ JSON-RPC استخراج می‌شوند |
| `call_tool_returns_result_after_connect` | فراخوانی `mcp.tools.call` → محتوای `content[0].text` پاسخ سرور به درستی برمی‌گردد |

Context ضبط‌کننده در تست‌ها روی **متد JSON-RPC در بدنهٔ درخواست**
dispatch می‌کند (نه روی URL) و برای `initialize`/`tools/list`/`tools/call`/
`notifications/initialized` پاسخ‌های canned می‌دهد — پوشش کامل مسیر
handshake بدون شبکه.

در CI: `fmt`، `clippy -D warnings`، ساخت `mcp.wasm` با
`RUSTFLAGS=-D warnings` (خروجی حدود ۴۵۳ کیلوبایت با هر پنج export)،
`cargo test --workspace`، و گارد kernel.

## ۴. پذیرش

- [x] پلاگین به‌صورت مستقل نصب/حذف می‌شود: فقط `plugin.toml` +
      `mcp.wasm`؛ هیچ کد MCP در host یا kernel نیست.
- [x] هندشیک `initialize` + `notifications/initialized` پیاده‌سازی شده
      و نشست در kv می‌ماند (تست‌های native).
- [x] `mcp.tools.list` و `mcp.tools.call` از پاسخ JSON-RPC (JSON یا
      SSE) ابزار را فهرست و اجرا می‌کنند (تست‌های native).
- [x] gate امنیتی: فقط `http:<host>` مجازِ `plugin.toml`؛ بررسی قطعی
      در host (`host_http_impl`) و fail-fast مهمان با `host_require`.
- [x] `cargo fmt --check` و `clippy -D warnings` و بیلد WASM سبز.
- [x] روی `main` push شده و CI سبز: اجرا
      [51903013306](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51903013306)
      و [51903595255](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51903595255).

## ۵. باقی‌ماندهٔ فاز ۸ و بعد

- **اتصال به سرور واقعی (معیار پذیرش نهایی):** تنظیم هاست واقعی در
  `plugin.toml` و اجرای `call mcp --tool mcp.connect --input '{"url":...}'`
  علیه یک سرور MCP واقعی؛ می‌توان در CI با یک سرور mock هم انجام داد.
- **احراز هویت سرور**: هدر `Authorization` از `secrets` (بعدها؛ سرورهای
  خصوصی نیاز دارند).
- **صفحه‌بندی `tools/list`**: فعلاً یک صفحه + `nextCursor` حفظ می‌شود؛
  حلقهٔ کامل صفحات برای سرورهای بزرگ.
- **وصله‌شدن به ایجنت**: مانند فاز ۷، نیاز به registry ابزار سراسری
  (`host_list_tools`) تا مدل بتواند ابزارهای MCP را در نوبت ببیند.
- **ابزارهای جانبی MCP**: `resources`/`prompts` خارج از معیار فاز ۸
  ماندند.
