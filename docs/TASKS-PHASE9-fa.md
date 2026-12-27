# فاز ۹ — پلاگین `store-woo` و پل HTTP (`host::serve`)

این سند کار انجام‌شدهٔ فاز ۹ را ثبت می‌کند: پلاگین WASM `store-woo` که به
REST API ووکامرس (`wc/v3`) و وردپرس (`wp/v2`) یک فروشگاه وصل می‌شود و
ابزارهای مدیریت فروشگاه را در اختیار ایجنت می‌گذارد، به‌همراه یک پل HTTP
سبک (`host::serve`، با دستور `rust-ai-shop serve`) که این ابزارها را
به کلاینت‌ها (مثل UI کاتلین) می‌رساند — بدون tokio، فقط با `Context::http`.

## ۱. تصمیم‌ها

| تصمیم | انتخاب | چرا |
|---|---|---|
| روش ارتباط با ووکامرس | **REST `wc/v3` روی `Context::http`** با Basic Auth | استاندارد ووکامرس؛ بدون crate شبکه، هم‌راستا با `model-openai` و `mcp` |
| اعتبارنامه | `wc_consumer_key`/`wc_consumer_secret` از سرویس `secrets` | کلید هرگز در کد یا فایل نمی‌ماند (الگوی فاز ۵) |
| آدرس فروشگاه | کلید kv `store:base_url` که ابزار `store.configure` تنظیم می‌کند | پیکربندی یک‌بار؛ بقیهٔ ابزارها از آن می‌خوانند |
| ابزارها | محصول (list/get/create/update/delete)، سفارش (list/get/update)، موجودی (update)، دسته‌بندی (list)، به‌علاوهٔ `store.configure` و `store.tools.list` | معیار پذیرش فاز: خواندن محصول/سفارش و نوشتن با تأیید |
| پل HTTP | **سرور HTTP/1.1 روی `std::net`** (بدون async) که ابزارهای یک پلاگین WASM را expose می‌کند | سبک‌ترین راه؛ همان هستهٔ Rust بعداً روی VPS اوبونتو اجرا می‌شود (فاز ۱۳) |
| احراز هویت پل | `Authorization: Bearer <token>` روی `/tools` و `/call`؛ `/health` آزاد | توکن از `--token` یا `RUST_AI_SHOP_SERVER_TOKEN` |
| secrets پل | `EnvSecrets` (`AISHOP_SECRET_<NAME>`) | کلیدها از محیط خوانده می‌شوند، نه از کد |

## ۲. اجزای اجراشده

### پلاگین (`plugins/store-woo/`)

- **`plugin.toml`**: `capabilities = ["log", "kv", "http:rustshop.kesug.com", "secrets"]`،
  `provides = store = 1.0.0`، `requires = storage = ^1`. کاربر قبل از نصب
  `http:` را به هاست واقعی فروشگاه خود تغییر می‌دهد.
- **`src/lib.rs`** (منطق خالص، تست‌پذیر native):
  - `woo_request`: یک درخواست REST با Basic Auth؛ آدرس
    `{base}/wp-json/wc/v3/...` (یا `wp/v2` برای وردپرس). پاسخ غیر-JSON یا
    غیر-2xx به `PluginError::Host` با `code`/`message` ووکامرس تبدیل می‌شود.
    User-Agent مرورگر می‌فرستد تا از challenge رد شود.
  - ابزارها: `store.configure`، `store.tools.list`،
    `store.products.list/get/create/update/delete`،
    `store.orders.list/get/update`، `store.inventory.update`،
    `store.categories.list`.
- **`src/challenge.rs`**: حل‌کنندهٔ چالش ضدربات میزبان (صفحهٔ `slowAES`):
  مقادیر `toNumbers` (کلید/IV/متن رمز) را از HTML می‌خواند، با AES-128-CBC
  بدون padding رمزگشایی می‌کند، و درخواست را با کوکی `__test=...` دوباره
  می‌فرستد. در برابر فروشگاه واقعی `rustshop.kesug.com` تأیید شده است.
- **`src/abi.rs`**: ABI اکسیسم (همان الگوی `mcp`) با افزودن `host_secret`.

### پل HTTP (`crates/host/src/serve.rs`)

- **`src/serve.rs`**: trait `ToolBackend`، `WasmBridge` (بارگذاری پلاگین از طریق
  `host::runtime::WasmRuntime`)، تابع خالص `route` و سرور `std::net`.
  (قبلاً `crates/server` جداگانه بود؛ حالا در host ادغام شده و دستور
  `rust-ai-shop serve` آن را اجرا می‌کند.)
- **گیت تأیید نوشتن** (`Approvals`): ابزارهای فهرست‌شده در `write_tools`
  (plugin.toml) بدون تأیید اجرا نمی‌شوند. اولین فراخوانی فقط توکن یک‌بارمصرف
  (۱۰ دقیقه اعتبار، متصل به همان `tool`+`input`) برمی‌گرداند و هیچ کاری
  اجرا نمی‌شود؛ فراخوانی دوم با `"approval": "<توکن>"` اجرا می‌کند. توکن
  غلط/منقضی → `403`. پاسخ `GET /tools` هم برای ابزارهای نوشتنی
  `"writes": true` دارد تا UI دکمهٔ تأیید نشان دهد.
- **مسیرها**: `GET /health`، `GET /tools`، `POST /call`
  (بدنهٔ `{"tool":"...","input":{...}}` → `{"result":...}` یا `{"error":"..."}`).
- **`src/main.rs`**: گزینه‌های `--plugins`، `--data`، `--plugin`، `--port`،
  `--host`، `--token`.

## ۳. اجرا

```bash
#_build_pلاگین
(cd plugins/store-woo && cargo build -p store-woo --release --target wasm32-wasip1)

#_secrets (کلید/کلیدواژهٔ ووکامرس)
export AISHOP_SECRET_WC_CONSUMER_KEY=ck_...
export AISHOP_SECRET_WC_CONSUMER_SECRET=cs_...

#_اجرای پل
cargo run -p host -- serve --plugins plugins --data ./data --port 8080 --token <توکن>

#_نمونه فراخوانی (خواندن — بدون تأیید)
curl -H "Authorization: Bearer <توکن>" -H "Content-Type: application/json" \
  -d '{"tool":"store.products.list","input":{"per_page":5}}' \
  http://127.0.0.1:8080/call

#_نمونه فراخوانی (نوشتن — دو مرحله)
# ۱) بدون approval → پاسخ requires_approval + توکن (هیچ کاری اجرا نمی‌شود)
# ۲) همان درخواست + "approval":"<توکن>" → اجرا
curl -H "Authorization: Bearer <توکن>" -H "Content-Type: application/json" \
  -d '{"tool":"store.products.create","input":{"name":"X"},"approval":"<توکن>"}' \
  http://127.0.0.1:8080/call
```

## ۴. معیار پذیرش و وضعیت — فاز ۹ مختومه اعلام شد

- ✅ کد، تست‌ها و CI سبز (fmt، clippy `-D warnings`، بیلد wasm، تست سرور زنده).
- ✅ پلاگین load می‌شود، ابزارها dispatch می‌شوند، احراز هویت پل کار می‌کند.
- ✅ اتصال به فروشگاه ووکامرس **واقعی** (`rustshop.kesug.com`): حل چالش
  ضدربات AES (کوکی `__test`)، خواندن لیست و جزئیات محصول و سفارش، ساخت
  محصول، و **تغییر وضعیت سفارش** (`pending` → `processing`) از مسیر پل
  HTTP — همگی تست شدند و دادهٔ آزمایشی پاک شد.
- ✅ **گیت تأیید نوشتن**: بدون توکن فقط `requires_approval` برمی‌گردد و
  هیچ نوشتنی انجام نمی‌شود؛ توکن غلط/تک‌بارمصرف/منقضی → `403`؛ با تأیید،
  ساخت و حذف محصول روی فروشگاه واقعی انجام شد. (تست‌های واحد + دود CI
  بدون شبکه + e2e زنده.)
- ✅ **مختومه** — ابزارهای مشتری/کوپن/گزارش با تصمیم کاربر به فاز بعد منتقل شدند و جزو معیار پذیرش فاز ۹ نیستند.
- 🔶 UI کاتلین (پوستهٔ موبایل) که به این پل وصل می‌شود — فاز بعد.
  (بند «حذف پلاگین اپ را خراب نکند» منوط به وجود اپ است.)