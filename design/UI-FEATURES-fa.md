# مشخصات کارکردی UI — rust-ai-shop (هارنس‌محور)

> این سند «امکانات و تنظیمات» هر صفحه را در برابر APIهای واقعی بک‌اند
> (`crates/host/src/serve.rs`، پلاگین‌ها) تعریف می‌کند. نقشهٔ بصری در
> [ui-map.html](ui-map.html) است (استایل + چیدمان).

اصل: **هست پروژه = هارنس ایجنت؛ فروشگاه فقط یک پلاگین است.** UI نباید
منطق دامنه داشته باشد؛ فقط نمایش و ارسال.

---

## ۱. چت (خانه) — صفحهٔ اصلی

| قابلیت | رفتار | API واقعی |
|---|---|---|
| پاسخ استریم | توکن‌به‌توکن در حباب، دکمهٔ «توقف» | `POST /v1/chat/completions` (SSE) |
| ارسال پیام | composer + `/` commands + `@` ارجاع | همان route |
| نمایش مراحل ایجنت | `ToolStepChip` به‌ازای هر `steps` از Turn | خروجی agent plugin |
| تأیید انسانی | `ApprovalCard` با hash آرگومان؛ تأیید/رد | گیت دو مرحله‌ای `POST /call` |
| نشست‌ها | نشست جدید، لیست، تغییر، حذف | SessionStore (agent) |
| حافظهٔ ایجنت | `memory.set/get` قابل مشاهده در steps | BuiltinTool |
| پیوست‌ها | تصویر/فایل → AttachmentInputRules | agent runtime |
| تعویض مدل/Provider | chip زیر composer؛ لیست از کاتالوگ | `GET /v1/models` |

## ۲. پنل فروشگاه (پلاگین `store-woo`)

| قابلیت | رفتار | ابزار/API |
|---|---|---|
| KPIها | فروش امروز، سفارش‌ها، کم‌موجود | سرویس `store` (reports) |
| محصولات | لیست + جستجو SKU/نام + فیلتر | `store.products.list/get` |
| ساخت/ویرایش محصول | فرم؛ نوشتن با تأیید | `store.products.create/update` |
| ویرایش سریع | موجودی/قیمت از لیست (swipe) | `store.products.update` |
| سفارش‌ها | فیلتر وضعیت، جزئیات، تغییر وضعیت | `store.orders.list/get/update_status` |
| مشتریان | لیست + جستجو | `store.customers.list` (فاز بعد) |
| کوپن/گزارش | لیست کوپن‌ها، گزارش فروش | فاز بعد |

## ۳. کشو — نشست‌ها + پلاگین‌ها

- لیست پلاگین‌ها با وضعیت (`loaded/started/stopped/failed`)، `provides`/`requires` — از رجیستری kernel
- نصب از URL/پوشه با راستی‌آزمایی امضای مانیفست + rollback — `host` installer
- فعال/غیرفعال کردن بدون بیلد APK
- رویدادهای چرخهٔ عمر هر پلاگین (`events`)

## ۴. تنظیمات (کامل)

### الف) فروشگاه
- آدرس ووکامرس (فقط HTTPS — `usesCleartextTraffic=false`)
- Consumer Key/Secret → **Android Keystore** فقط (trait `Secrets`)؛ هیچ‌وقت در Rust/فایل/APK
- «تست اتصال» → فراخوانی سبک `store` + نمایش خطای ساختاریافته
- نسخهٔ API (wc/v3)، timeout و retry محدود
- پروفایل چندفروشگاهی (هرکدام secret جدا)

### ب) Provider مدل
- افزودن چند Provider: نام، Base URL، API Key (Keystore)
- کاتالوگ مدل از `/v1/models`؛ انتخاب مدل پیش‌فرض per-session
- پارامترهای_turn: دما/حد توکن (در صورت پشتیبانی `model-openai`)

### ج) رفتار ایجنت
- حالت دسترسی: کامل / فقط‌خواندنی / بپرس
- سیاست تأیید: High/Critical همیشه تأیید؛ قانون auto-approve برای Low قابل تنظیم
- پاک‌کردن حافظهٔ نشست (`memory` / session)

### د) داده و حریم خصوصی
- ذخیره: SQLite (پلاگین `storage-sqlite`)
- retain لاگ‌ها + خروجی audit (Room/JSONL)
- Backup خاموش (طبق README)

### هـ) ظاهر
- تم روشن/تیره/سیستم، اندازهٔ متن، وزیرمتن، RTL ثابت

## ۵. نگاشت UI → بک‌اند (خلاصه)

| UI | API |
|---|---|
| هدر/chip سلامت | `GET /health` |
| لیست ابزارها/پلاگین‌ها | `GET /tools` + رجیستری |
| هر عملیات فروشگاه/تأیید | `POST /call` (گیت approval با hash) |
| چت/استریم/مدل | `POST /v1/chat/completions` + `GET /v1/models` |
| کلیدها | Keystore (پوسته Kotlin) فقط |

## ۶. ترتیب پیاده‌سازی پیشنهادی

1. **MVP (فاز ۶ ROADMAP):** چت + تنظیمات (فروشگاه/Provider) + وضعیت پلاگین‌ها — «پوسته یک نوبت واقعی اجرا می‌کند»
2. پنل فروشگاه (خواندن) + KPI
3. نوشتن با تأیید (محصول/سفارش) + کشوی نصب/حذف پلاگین
4. لاگ/audit + MCP + مشتری/کوپن/گزارش