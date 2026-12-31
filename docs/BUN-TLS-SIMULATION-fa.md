# شبیه‌سازی درخواست bun در Rust

این سند توضیح می‌دهد سطح رایگان `opencode` (Zen) چطور با Rust، درون host،
شبیه‌سازی شده است. شبیه‌سازی دو لایه دارد:

1. **لایهٔ TLS** — تا ClientHello (اثر انگشت جِی‌ای۳/جِی‌ای۴) مثل bun باشد.
2. **لایهٔ HTTP** — تا هدرها، هویت، و بدنهٔ درخواست مثل ترافیک CLI خود opencode
   باشد.

هر دو لایه داخل خود برنامه اجرا می‌شوند؛ دیگر هیچ پروسهٔ `bun` اجرا نمی‌شود
(commit `6f5504d` جای `bunhttp.rs` را گرفت).

## چرا TLS مهم است؟

upstream سرویس رایگان روی لایهٔ TLS اثر انگشت کلاینت را بررسی می‌کند. با یک
درخواست کاملاً یکسان از نظر HTTP، پاسخ از bun برابر `200` است، ولی با
`rustls` یا curl و پیش‌فرض‌های BoringSSL برابر `429 FreeUsageLimitError`.
پس فقط کافی نیست هدرها و بدنه درست باشند؛ دست‌دادن (handshake) هم باید
پروفایل bun را داشته باشد.

## ۱. لایهٔ TLS — `crates/host/src/tls_http.rs`

- یک `wreq::Client` مشترک برای کل پروسه (`OnceLock` + connection pool).
- یک Tokio runtime چندرشته‌ای مشترک؛ `runtime.block_on` هر فراخوانی همگام
  `Context::http` را اجرا می‌کند.
- در `crates/host/src/runtime.rs` هر درخواست `https://` به `tls_http::fetch`
  می‌رود؛ HTTP ساده روی `ureq` می‌ماند.
- `wreq 0.16.5` از `btls` / `btls-sys 0.5.6` استفاده می‌کند، یعنی BoringSSL
  واقعی — نه rustls.

### پروفایل ClientHello (`bun_tls_options`)

| ویژگی | مقدار |
| --- | --- |
| ALPN | فقط `http/1.1` |
| گروه‌ها (curves) | `X25519MLKEM768:X25519:P-256:P-384` |
| cipher suiteها | ۱۷ مورد، به ترتیب bun، TLS 1.3 اول |
| `preserve_tls13_cipher_list` | روشن |
| OCSP stapling | روشن |
| SCT (signed certificate timestamps) | روشن |
| `permute_extensions` | خاموش (ترتیب اکستنشن‌ها دست‌نخورده) |
| GREASE | خاموش |
| `sigalgs` | ۱۴ مورد به ترتیب bun (جدول پایین) |

**۱۷ cipher (به همین ترتیب):**

```text
TLS_AES_128_GCM_SHA256
TLS_AES_256_GCM_SHA384
TLS_CHACHA20_POLY1305_SHA256
TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA
TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA
TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA
TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA
TLS_RSA_WITH_AES_128_GCM_SHA256
TLS_RSA_WITH_AES_256_GCM_SHA384
TLS_RSA_WITH_AES_128_CBC_SHA
TLS_RSA_WITH_AES_256_CBC_SHA
```

**۱۴ sigalg (به همین ترتیب، دقیقاً ترتیب bun):**

| # | نام | کد |
| --- | --- | --- |
| ۱ | `ecdsa_brainpoolP384r1_sha384` | `0x0905` |
| ۲ | `ecdsa_brainpoolP512r1_sha512` | `0x0906` |
| ۳ | `ecdsa_brainpoolP256r1_sha256` | `0x0904` |
| ۴ | `ecdsa_secp256r1_sha256` | `0x0403` |
| ۵ | `rsa_pss_rsae_sha256` | `0x0804` |
| ۶ | `rsa_pkcs1_sha256` | `0x0401` |
| ۷ | `ecdsa_secp384r1_sha384` | `0x0503` |
| ۸ | `rsa_pss_rsae_sha384` | `0x0805` |
| ۹ | `rsa_pkcs1_sha384` | `0x0501` |
| ۱۰ | `rsa_pss_rsae_sha512` | `0x0806` |
| ۱۱ | `rsa_pkcs1_sha512` | `0x0601` |
| ۱۲ | `ed25519` | `0x0807` |
| ۱۳ | `ecdsa_secp521r1_sha512` | `0x0603` |
| ۱۴ | `rsa_pkcs1_sha1` | `0x0201` |

### پچ BoringSSL برای brainpool

BoringSSL اصلی سه اسکیم امضای brainpool را ندارد. بنابراین BoringSSL در
`crates/host/vendor/boringssl` وندور شده و
`crates/host/vendor/boringssl-brainpool.patch` (۴۹ خط) این‌ها را اضافه می‌کند:

- تعریف `SSL_SIGN_ECDSA_BRAINPOOLP256R1_SHA256` (`0x0904`)،
  `...P384R1_SHA384` (`0x0905`) و `...P512R1_SHA512` (`0x0906`) در
  `include/openssl/ssl.h`.
- ثبت آن‌ها در جدول `kSignatureAlgorithms` در `ssl/ssl_privkey.cc` (با
  `NID_brainpoolP256r1` و ...).
- اضافه‌کردن نام‌ها به جدول `SignatureAlgorithmName` و بزرگ‌کردن
  `kMaxSignatureAlgorithmNameLen` از ۲۴ به ۳۲.
- فایل‌های تغییریافته: `include/openssl/ssl.h` و `ssl/ssl_privkey.cc`.

### تنظیمات build (`.cargo/config.toml`)

```toml
[env]
BORING_BSSL_SOURCE_PATH = { value = "crates/host/vendor/boringssl", relative = true }
BORING_BSSL_ASSUME_PATCHED = "1"
CC = "clang"
CXX = "clang++"
```

- `BORING_BSSL_SOURCE_PATH` به درخت وندورشده اشاره می‌کند تا `btls-sys` از
  crates.io دانلودش نکند.
- `BORING_BSSL_ASSUME_PATCHED=1` جلوی اعمال دوبارهٔ پچ‌های خود `btls-sys` را
  می‌گیرد (چون وندور از قبل پچ‌شده است).
- CMake بوریس‌اس‌اس‌ال فلگ‌های مخصوص clang می‌فرستد؛ پس `CC/CXX` روی clang
  است.
- روی اندروید، CI (job «build single APK») با NDK 27 همان BoringSSL را با
  clang خود NDK کراس‌کامپایل می‌کند و `libc++_shared.so` را در
  `jniLibs/arm64-v8a` کنار `libhost_android.so` می‌گذارد.

### نتیجهٔ اندازه‌گیری (commit `6f5504d`)

- JA4 کلاینت: `t13h11712_5b57614c22b0_925d8fb1cab1` — یکسان با bun.
- پاسخ `200` از `https://opencode.ai/inference/openai/v1/chat/completions`
  با هویت تازه.
- حجم کتابخانهٔ TLS حدود ۴.۱ مگابایت (strip‌شده) در برابر ۶۰ مگابایت باینری bun.

## ۲. لایهٔ HTTP — پلاگین `plugins/zenproxy/src/lib.rs`

### هدرها (`wire_headers`)

| هدر | مقدار |
| --- | --- |
| `Authorization` | `Bearer public` (یا secret `zen_api_key`) |
| `Content-Type` | `application/json` |
| `Accept` | `application/json, text/event-stream` |
| `User-Agent` | `opencode/latest/2.6.7/cli` |
| `traceparent` | `00-<32hex trace>-<16hex span>-01` |
| `b3` | `<trace>-<span>-1-<16hex parent>` |
| `x-opencode-client` | `cli` |
| `x-opencode-project` | ۴۰ hex (شکل `sha1("directory:<path>")`) |
| `x-opencode-session` | `ses_…` |
| `x-opencode-session-id` | همان `ses_…` |
| `x-session-affinity` | همان `ses_…` |
| `x-session-id` | همان `ses_…` |

### هویت سشن (`ZenIdentity::mint`)

شناسهٔ `ses_` از شکل خود opencode ساخته می‌شود: ۱۲ رقم hex اول برابر
`~(ms * 0x1000 + counter) & 0xFFFFFFFFFFFF` (تایم‌استمپ میلی‌ثانیه‌ای که
upstream از آن برای تازگی سشن استفاده می‌کند) و ۱۴ کاراکتر base62 تصادفی.
`x-opencode-project` هم ۴۰ hex شبه‌sha1 است. جفت هویت با هم ساخته و (در صورت
لزوم) با هم عوض می‌شوند.

### بدنه (`wire_body`)

- `messages` با پیام system که preamble
  `You are an AI agent running in OpenCode…` را جلو می‌اندازد (اگر از قبل
  نباشد).
- `tools`: شش ابزار با شکل خود opencode (`edit`, `glob`, `grep`, `read`,
  `shell`, `write`) و ابزارهای فراخوان با نام جدید به همان‌ها merge می‌شوند.
- `stream: true` در مسیر مستقیم. همین باعث می‌شود upstream پاسخ را به شکل
  **SSE** (`data: {json}\n\n` تا `data: [DONE]`) برگرداند.

### پاسخ SSE و چرخهٔ ۴۲۹

- `parse_sse_chat` بدنهٔ SSE را جمع می‌کند: `delta.content`،
  `delta.reasoning_content` (به‌عنوان fallback)، `delta.tool_calls` (merge با
  `index`)، `usage` و خطاهای `error` داخل استریم. `decode_chat` اول JSON ساده
  را امتحان می‌کند و بعد SSE.
- اگر upstream `429` با بدنهٔ `FreeUsageLimitError` بدهد، یک بار هویت سشن عوض
  می‌شود و همان تلاش تکرار می‌شود. `429`/`5xx`/خطای انتقال روی همان مدل یک
  بار دیگر هم با backoff کوتاه (۵۰۰ms، با سقف ۳ ثانیه و احترام به
  `Retry-After`) تکرار می‌شود و بعد زنجیرهٔ همهٔ مدل‌های رایگان (حداکثر ۱۶
  مدل) امتحان می‌شود. نتیجهٔ هر مدل در KV (`zen:model_health`) ذخیره می‌شود تا
  تماس بعدی مدل سالم را جلو بیندازد و مدل در cooldown را عقب ببرد. خطای نهایی
  حکم اولین مدل درخواستی است، همراه `Retry-After` اگر upstream داده باشد.
  این ۴۲۹ معمولاً پنجرهٔ ساعتی سهمیهٔ رایگان است و شبیه‌سازی TLS آن را دور
  نمی‌زند.

## ۳. تست و بازتولید

```bash
# تست‌های واحد (cipher/sigalg/هدر/SSE و ...)
cargo test -p zenproxy -p agent --lib
cargo test -p host --lib

# اجرای زنده از خود host با پلاگین WASM (نه curl)
cargo build -p zenproxy -p agent --release --target wasm32-wasip1
cp target/wasm32-wasip1/release/zenproxy.wasm /tmp/zen-test-plugins/zenproxy/plugin.wasm
cp target/wasm32-wasip1/release/agent.wasm   /tmp/zen-test-plugins/agent/plugin.wasm

./target/debug/rust-ai-shop --plugins /tmp/zen-test-plugins --data /tmp/zen-live-data \
  call zenproxy --tool model.chat --input '{"model":"mimo-v2.6-flash-free","messages":[{"role":"user","content":"Reply with exactly: OK"}]}'
```

## ۴. محدودیت‌ها

- شبیه‌سازی روی **TLS ClientHello** و **HTTP** است؛ پشتهٔ TCP/IP یا اثر انگشت
  HTTP/2 جداگانه‌ای ست نشده (ALPN روی `http/1.1` است).
- سهمیهٔ رایگان hourly است؛ بعد از چند درخواست موفق همچنان
  `429 FreeUsageLimitError` با `retry-after` برمی‌گردد.
- مسیر مستقیم (بدون gateway محلی) استفاده می‌شود؛ `127.0.0.1:8888` دیگر probe
  نمی‌شود.

## ۵. فایل‌های مرتبط

- `crates/host/src/tls_http.rs` — کلاینت TLS با پروفایل bun
- `crates/host/src/runtime.rs` — مسیر کردن `https://` به `tls_http::fetch`
- `crates/host/vendor/boringssl/` — BoringSSL وندورشده
- `crates/host/vendor/boringssl-brainpool.patch` — پچ سه اسکیم brainpool
- `.cargo/config.toml` — انتخاب BoringSSL وندور و clang
- `.github/workflows/ci.yml` — ساخت بک‌اند اندروید و کپی `libc++_shared.so`
- `plugins/zenproxy/src/lib.rs` — هدرها، هویت سشن، بدنه، SSE، چرخش ۴۲۹
- `plugins/agent/src/lib.rs` — خواندن قرارداد `{content, tool_calls}` از
  `model.chat`
- commits: `6f5504d` (TLS)، `68be07b` (SSE)، `a892d64` (قرارداد agent)
