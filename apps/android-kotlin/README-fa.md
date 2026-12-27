# اپلیکیشن اندروید Kotlin — rust-ai-shop

پوستهٔ Compose/Material3 برای هاست Rust (`crates/host/src/serve.rs`).
این README فقط هستهٔ شبکه و مدل‌های داده را پوشش می‌دهد (فاز UI جدا).

## ساختار

```
apps/android-kotlin/
  build.gradle.kts            (root, apply false)
  settings.gradle.kts
  gradle/libs.versions.toml   AGP 9.4.1 / Kotlin 2.3.21 / Compose BOM 2024.10.01
  app/
    build.gradle.kts          minSdk 26, targetSdk 34, compileSdk 35*
    src/main/java/ai/rustaishop/core/
      ApiClient.kt            OkHttp + sealed ApiError + SSE
      Models.kt               kotlinx.serialization DTOها
      KeystoreBridge.kt       Android Keystore (AES-GCM) — سکرت‌ها فقط اینجا
    src/main/res/xml/network_security_config.xml
    src/test/java/ai/rustaishop/core/
      ApiClientTest.kt        MockWebServer: mint/confirm, 401/403/404/502, SSE
      SseParsingTest.kt       parseSseLine + validateBaseUrl
```

* در این محیط فقط `android-35` نصب بود (`/tmp/opencode/sdk/android-sdk`)،
  پس `compileSdk = 35` و `targetSdk = 34` است. روی ماشین با android-34
  نصب‌شده، compileSdk را هم 34 بگذارید.

## قرارداد API (از serve.rs)

| متد | مسیر | احراز | پاسخ |
|---|---|---|---|
| GET | `/health` | ندارد | `HealthStatus` (`{ok,upstream,via,models,source}` یا `{status:"ok"}`)؛ 503 وقتی پلاگین ناسالم است |
| GET | `/tools` | Bearer | `{tools:[{name,description,input_schema,writes?}]}` |
| POST | `/call` | Bearer | `{result}` یا `{error}`؛ ابزار نوشتاری بدون `approval` → `{requires_approval:true,approval,tool,input,expires_in:600}` (هیچ کاری اجرا نمی‌شود) |
| GET | `/v1/models` | Bearer | OpenAI list: `{object:"list",data:[{id,object,created,owned_by}]}` |
| POST | `/v1/chat/completions` | Bearer | OpenAI chat.completion؛ با `stream:true` فریم‌های SSE (`data: ...` + `[DONE]`) |

مسیرهای پلاگین store-woo (از `plugin.toml`، همه از طریق همان `/call` در کلاینت):
`GET /products`, `GET /products/{id}`, `POST /products`, `PUT /products/{id}`,
`DELETE /products/{id}`, `GET /orders`, `GET /orders/{id}`, `PUT /orders/{id}`,
`PUT /inventory/{id}`, `GET /categories`.
ابزارهای نوشتاری: `store.products.create/update/delete`, `store.orders.update`,
`store.inventory.update` — همه زیر گیت تأیید دومرحله‌ای.

### جریان تأیید (دو مرحله)

1. `mintApproval(tool, input)` → `CallResult.ApprovalRequired(ApprovalRequest)` — توکن فقط در حافظه نگه داشته می‌شود.
2. `confirmApproved(request, serializer)` با **دقیقاً همان** input → سرور توکن را مصرف می‌کند (تک‌مصرف، ۱۰ دقیقه).
   توکن اشتباه/منقضی → `403 {"error":"approval token ..."}` → `ApiError.Forbidden`.

### خطاها (`ApiError` sealed)

`Unauthorized(401)`, `Forbidden(403)`, `NotFound(404)`, `BadGateway(502)`,
`Unavailable(503)`, `Server(other)`, `BadRequest(400)`, `Network`,
`InvalidResponse`, `MissingApprovalToken`. هیچ پیام خطایی سکرت/توکن را در بر ندارد.

## تنظیمات اتصال

- Base URL پیش‌فرض: `http://127.0.0.1:8080` (فقط لوکال).
- قابل تغییر در تنظیمات کاربر؛ `validateBaseUrl()` اعتبارسنجی می‌کند:
  HTTP فقط برای لوکال (`127.0.0.1`/`localhost`/`10.0.2.2`)، سرور راه‌دور فقط HTTPS.
  در `network_security_config.xml` هم cleartext فقط برای لوکال باز است.
- توکن Bearer از `KeystoreBridge` خوانده می‌شود (`bridge_token`)؛ هرگز در لاگ/UI نمایش داده نمی‌شود.

## بیلد و تست

پیش‌نیاز: JDK 17+، Android SDK (پلتفرم android-35 + build-tools 35.0.0 در این محیط).

```bash
cd apps/android-kotlin
# sdk.dir را در local.properties بگذارید (در این محیط: /tmp/opencode/sdk/android-sdk)
./gradlew :app:testDebugUnitTest   # تست‌های واحد (MockWebServer)
./gradlew :app:assembleDebug       # APK دیباگ
```

> نکتهٔ محیط: دانلود از `dl.google.com` در این sandbox ناپایدار بود
> (گاهی 404/قطعی)؛ اگر اولین بیلد به‌خاطر شبکه خطا داد، دوباره اجرا کنید.
