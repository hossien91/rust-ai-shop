# نقشه راه rust-ai-shop

**هدف:** یک هستهٔ Rust که ایجنت مغز آن است و همه‌چیز دیگر (ابزارها، فروشگاه، پلاگین‌ها، درگاه‌ها) به‌صورت پلاگین به آن متصل می‌شود، بدون بیلد مجدد اپ قابل تغییر/آپدیت/عیب‌یابی باشد، و zenproxy را هم اجرا کند.

**اپ مرجع:** `leverpol9797/ai-shop-manager` (اندروید Kotlin/Compose، ۸ ماژول Gradle، موتور KMP Agent Runtime). این ریپو فقط برای خواندن و مقایسه است؛ بازنویسی اینجاست.

**وضعیت:** پیش‌نویس نقشه؛ تصمیم‌ها در بخش ۹ باید تأیید شوند.

---

## ۱. شواهد بررسی‌شده (دسامبر ۲۰۲۶)

| موضوع | پروژه | ستاره | نتیجهٔ بررسی برای ما |
|---|---|---|---|
| پلاگین WASM | [extism](https://github.com/extism/extism) | ۵٬۸۹۱ | لایهٔ سندباکس روی wasmtime ؛ بهترین گزینه برای «همه‌چیز پلاگین» |
| runtime WASM | [wasmtime](https://github.com/bytecodealliance/wasmtime) | ۱۹٬۰۳۴ | اندروید رسماً پشتیبانی می‌شود ولی «کم‌آزمایش»؛ باید روی CI واقعاً بیلد شود |
| async | [tokio](https://github.com/tokio-rs/tokio) | ۳۴٬۱۹۵ | پایهٔ شبکه/فرآیند در هسته |
| MCP | [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | ۴٬۲۷۲ | رسمی و فعال؛ کلاینت MCP هسته |
| کلاینت LLM | [rig](https://github.com/0xPlaygrounds/rig) | ۹٬۵۳۰ | فعال؛ ولی مسیر OpenAI-compatible را خودمان هم می‌توانیم با `reqwest` بزنیم |
| کلاینت LLM | [rust-genai](https://github.com/jeremychone/rust-genai) | ۹۸۱ | چند-پرووایدری؛ گزینهٔ جایگزین |
| ایجنت Rust | [chidori](https://github.com/ThousandBirdsInc/chidori) | ۱٬۳۷۱ | durable/resumable؛ الگوی خوب برای حلقهٔ ایجنت |
| ایجنت Rust | [mobius](https://github.com/citizenhicks/mobius) | ۷۰۱ | کوچک و embedded؛ نزدیک‌ترین فلسفه به درخواست ما |
| Node کامل | [nodejs-mobile](https://github.com/nodejs-mobile/nodejs-mobile) | ۸۹۹ | تنها راه بالغ برای اجرای مستقیم zenproxy (Node 18، ریلیز ۲۰۲۴) |
| JS سبک | [deno](https://github.com/denoland/deno) | ۱۰۹٬۱۶۷ | Rust؛ برای اندروید باید خودمان بیلد کنیم؛ deno_core برای پلاگین JS |
| JS سبک | [rquickjs](https://github.com/DelSkayn/rquickjs) | ۱٬۰۹۲ | اتصال Rust به QuickJS؛ سبک ولی بدون Node |

## ۲. تصمیم‌های معماری (پیشنهادی)

| موضوع | تصمیم | دلیل |
|---|---|---|
| زبان هسته | Rust (edition 2024، آخرین stable) | ایمنی، async، native اندروید |
| چارچوب اپ اندروید | Kotlin/Compose به‌عنوان پوسته؛ هسته Rust از طریق JNI | بازنویسی UI اندروید در Rust یعنی از دست دادن Compose و Keystore/Room |
| مرز پلاگین | WASM با [extism](https://github.com/extism/extism) + capability-based host functions | سندباکس واقعی، هر دو جهت (Rust/JS/Go ...) |
| موتور ایجنت | خودمان، الگوگرفته از [mobius](https://github.com/citizenhicks/mobius) و [chidori](https://github.com/ThousandBirdsInc/chidori) | API دقیق برای turn/approval/session مثل KMP فعلی |
| کلاینت مدل | OpenAI-compatible با `reqwest`؛ [rig](https://github.com/0xPlaygrounds/rig) اختیاری | اپ فعلی همین پروتکل را می‌خواهد |
| MCP | [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | رسمی |
| ذخیره‌سازی | SQLite (rusqlite) یا JSONL برای لاگ/نشست | همان دادهٔ اپ فعلی |
| تنظیمات/کلیدها | Keystore اندروید از طریق پوسته Kotlin؛ در Rust فقط یک trait | کلید هرگز در Rust یا فایل‌های معمولی نماند |
| اجرای zenproxy | فرآیند Node از طریق nodejs-mobile (ABI arm64) به‌عنوان یک «پلاگین native» | همان کد فعلی بدون بازنویسی |

## ۳. ساختار crateها

```
rust-ai-shop/
  Cargo.toml            (workspace)
  crates/
    core/               # types: ids, messages, items, errors (no I/O)
    agent/              # the agent loop: turn, tools registry, approvals, session
    runtime-host/       # extism plugin host + capability grants
    runtime-openai/     # OpenAI-compatible model client
    store-woo/          # WooCommerce client (module)
    mcp/                # MCP client
    gateway/            # channel adapters (telegram/bale/rubika) later
    node-host/          # runs nodejs-mobile for plugins that need Node
    android-bridge/     # JNI entry points (cdylib) used by the Kotlin shell
  apps/
    android/            # Kotlin/Compose shell (reference: ai-shop-manager)
    server/             # optional Ubuntu VPS binary
  plugins/
    hello-tool/         # sample WASM plugin
```

قواعد وابستگی (همان مدل اپ فعلی): `core` به هیچ crate؛ `agent` → `core`; بقیه → `core` (+ `agent` اگر لازم)؛ هرگز `android-bridge` از featureها import نشود.

## ۴. مراحل

| فاز | کار | معیار پذیرش |
|---|---|---|
| ۰ | Scaffold: workspace، CI اندروید (NDK arm64)، یک تست | CI سبز، APK با یک library Rust |
| ۱ | `core`: types و traitهای ابزار/پیام/خطا | تست واحد؛ هیچ I/O در core |
| ۲ | `runtime-host`: بارگذاری WASM با extism، manifest، capability (log، kv، http محدود) | یک پلاگین نمونه اجرا و تست می‌شود |
| ۳ | `agent`: حلقهٔ نوبت، registry ابزار، تأیید (hash آرگومان)، نشست | تست‌های JVM/Rust؛ رفتار مشابه اپ فعلی |
| ۴ | `runtime-openai` + JNI: پوستهٔ Kotlin یک نوبت واقعی اجرا می‌کند | روی emulator/دستگاه، پاسخ مدل واقعی |
| ۵ | پلاگین‌های ابزار: logs، filesystem محدود، shell با تأیید، system status | هر ابزار یک پلاگین WASM؛ نصب/حذف بدون بیلد |
| ۶ | `store-woo` به‌صورت پلاگین/ماژول | همان عملیات فروشگاه اپ فعلی |
| ۷ | `node-host` (nodejs-mobile arm64) + نصب zenproxy به‌عنوان پلاگین native | zenproxy داخل اپ بالا بیاید و `/health` جواب دهد |
| ۸ | aether: باینری‌های arm64 در assets، فرآیند و تنظیمات (کلیدها Keystore) | SOCKS5 محلی روی دستگاه |
| ۹ | به‌روزرسانی/عیب‌یابی: نصب پلاگین از فایل/URL، نسخه‌ها، لاگ ساختاریافته، rollback | یک پلاگین بدون بیلد APK ارتقا یا برگشت داده شود |
| ۱۰ | Gateway (تلگرام/بله/روبیکا) به‌صورت پلاگین | پیام از تلگرام به ایجنت برسد |
| ۱۱ | حالت سرور Ubuntu (`apps/server`) | همان هسته روی VPS |

## ۵. مدل امنیت

- پلاگین‌ها WASM سندباکس‌شده با capability صریح: `log`, `kv`, `http(hosts)`, `fs(scope)`, `process(spawn با تأیید)`.
- پلاگین native (node/aether) با manifest امضاشده و تأیید کاربر نصب می‌شود؛ نه هر فایل دلخواه.
- مدل هرگز تأیید نمی‌دهد؛ تأیید به hash آرگومان‌ها گره خورده (همان اصل اپ فعلی).
- کلیدها فقط در Keystore اندروید (پوسته Kotlin)؛ هیچ کلیدی در Rust یا فایل‌های dep نیست.

## ۶. ریسک‌ها و کاهش

| ریسک | کاهش |
|---|---|
| wasmtime روی اندروید «کم‌آزمایش» است | فاز ۰/۲ روی CI واقعاً بیلد و اجرا شود؛ اگر شکست خورد، جایگزین: wasmer یا QuickJS-WASM |
| nodejs-mobile از Node 18 قدیمی است | فقط برای پلاگین Node؛ هسته مستقل است؛ امکان بیلد سفارشی در آینده |
| حجم APK (arm64 Node ~۶۰MB) | فقط arm64؛ Node فقط اگر پلاگین Node نصب شود |
| JNI و دو زبان | مرز باریک: فقط `android-bridge` با چند تابع |
| aether کلید WireGuard دارد | Keystore + فایل داخلی؛ هرگز در APK یا git |

## ۷. معیار نهایی «موفق»

1. یک هستهٔ Rust که ابزارها و پلاگین‌ها را از registry می‌گیرد.
2. نصب/حذف/آپدیت یک پلاگین بدون بیلد APK.
3. اجرای zenproxy داخل اپ.
4. ایجنت بتواند فایل‌ها را ویرایش کند، تست اجرا کند، لاگ بخواند و خودش یک پلاگین بنویسد و (با تأیید) نصب کند.
5. همان هسته روی Ubuntu VPS هم اجرا شود.

## ۸. تصمیم‌های اولیه برای فاز ۰

1. شروع با `:engine` در همین اپ فعلی (JNI در `ai-shop-manager`) یا کل اپ جدید از صفر در `rust-ai-shop`؟ (پیشنهاد: ریپوی جدید، اپ فعلی فقط رفرنس)
2. ABI: فقط `arm64-v8a` در ابتدا؟
3. برای zenproxy: nodejs-mobile یا Deno؟
4. موتور WASM: extism/wasmtime را اول امتحان کنیم یا wasmer؟
