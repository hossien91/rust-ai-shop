# گزارش پیشرفت و پیاده‌سازی فاز ۵: پیکربندی (Config)، ذخیره‌سازی SQLite و مدیریت امن رازها (Secrets)

در این فاز، مطابق با معماری مینی‌مال میزبان (Host) و الگوی همه‌چیز-به‌عنوان-پلاگین، سیستم‌های پیکربندی، ذخیره‌سازی پایدار و مدیریت امن کلیدها و رازها به پروژه افزوده شدند و تمام تست‌ها با موفقیت کامل پاس شدند.

## ۱. خلاصه اقدامات انجام‌شده در فاز ۵

1. **طراحی معماری پلاگین‌های Native و بدون بیلد (`docs/NATIVE-PLUGINS-fa.md`):**
   - تعیین تکلیف محدودیت‌های امنیتی پلتفرم اندروید (W^X، سیاست‌های SELinux و محدودیت‌های `dlopen`/`exec` در API 29+).
   - تبیین رویکرد ترکیبی: WASI/WASM به عنوان استاندارد جهانی بدون نیاز به بیلد مجدد، Sidecar برای محیط‌های لینوکسی/سرور، و قرارداد C-ABI برای توسعه ماژولار.

2. **ماژول پیکربندی (`crates/host/src/config.rs`):**
   - پیاده‌سازی ساختار `Config` شامل بخش‌های `storage` (Jsonl یا Sqlite) و `secrets` (Unavailable یا Env).
   - اعسارپذیری از مقادیر ناشناخته (`deny_unknown_fields`) و تست‌های جامع در `crates/host/tests/config.rs`.

3. **پلاگین ذخیره‌سازی SQLite (`plugins/storage-sqlite`):**
   - پیاده‌سازی کامل موتور ذخیره‌سازی پایدار بر بستر `rusqlite` (نسخه `0.40.2` سازگار با نسخه Rust فضای کاری).
   - پشتیبانی از حالت WAL، تراکنش‌های ایمن، متدهای `get`/`set`/`remove` و مدیریت پویای مسیرها و تست‌های هم ارزی (Thread-safety با Mutex و Send + Sync).

4. **ماژول مدیریت رازها (`crates/host/src/secrets.rs`):**
   - تعریف `trait Secrets` برای انتزاع دسترسی به کلیدها و رازها.
   - پیاده‌سازی `UnavailableSecrets` (پیش‌فرض امن)، `MemorySecrets` و `EnvSecrets` (برای خواندن متغیرهای محیطی با پیشوند استاندارد `AISHOP_SECRET_`).
   - اتصال یکپارچه به لایه سرویس‌های میزبان (`BuiltinsServices`) و بازنویسی متدهای مرتبط.

## ۲. وضعیت تست‌ها و کیفیت کد
- تمام تست‌های واحد و یکپارچه‌سازی در کل فضای کاری (`workspace`) با موفقیت اجرا و **پاس شدند** (شامل تست‌های `config`، `secrets`، `storage-sqlite`، `sidecar` و ماژول‌های قبلی).
- دستور `cargo clippy` با پرچم `-D warnings` بدون هیچ‌گونه اخطار یا خطایی با موفقیت اجرا شد.

## ۳. جداسازی از host (ویرایش بدون بیلد)

- **`crates/config`:** ماژول `config` از `host` به کریت مستقل منتقل شد؛ `host`
  فقط re-export می‌کند و با `--config FILE` (یا `config.toml` پیش‌فرض) خوانده
  می‌شود. فایل نام‌برده باید وجود داشته باشد و parse شود؛ فایل پیش‌فرض می‌تواند
  غایب باشد (مقادیر پیش‌فرض). محتوای خراب هرگز پوشانده نمی‌شود.
- **`plugin-sdk/src/secrets`:** trait `Secrets` و پیاده‌سازی‌های
  `Unavailable`/`Memory`/`Env` به `plugin-sdk` رفت (جزیرهٔ `std` در crate
  بدون `std`)؛ `host::secrets` فقط re-export است.

## ۴. انتخاب backend ذخیره‌سازی + spawn هنگام boot

- **`InstallOptions.storage`:** `install_with` بر اساس `config.storage.backend`
  تصمیم می‌گیرد: `jsonl` (پیش‌فرض) فروشگاه داخلی `storage.json` را باز و ثبت
  می‌کند؛ `sqlite` هیچ فایلی باز نمی‌کند و `Builtins::storage` برابر `None` است.
- **`apply_storage_backend` (host::lib):** بعد از discovery — در حالت `jsonl`
  پلاگینی که `storage` را وعده داده skip می‌شود (با یادداشت در stderr، چون
  register با `ServiceAlreadyProvided` شکست می‌خورد)؛ در حالت `sqlite` اگر هیچ
  ارائه‌دهنده‌ای وجود نداشته باشد `MissingStorageProvider` خطا می‌دهد (fail-closed).
- **`SidecarRuntime::spawn_registered`:** پلاگین‌های `[sidecar]`دارِ ثبت‌شده را
  از spawn تا `load`/`provide`/`start` و health پینگ پیش می‌برد؛ capabilityها از
  مانیفست (مرز اعتماد: نصب، امضا را بررسی کرده) و هم‌زمان در registry grant
  می‌شوند. هر شکست، پلاگین را Failed می‌کند تا وابستگان دلیل واضح ببینند.
- **پروکسی `SidecarStorage`:** سرویس `storage` در registry یک شیء Rust است که
  از طریق همان پروتکل JSON-line با فرآیند sidecar حرف می‌زند
  (`kv.set`/`kv.get`/`kv.del`)؛ خواندن‌ها مانند JSONL به `None` تنزل می‌کنند و
  نوشتن‌ها خطا را گزارش می‌کنند. آخرین دسته، فرآیند را می‌کُشد.
- **`status`/`events`:** sidecarها قبل از `boot` spawn می‌شوند تا سرویس‌هایشان
  پیش از شروع وابستگان موجود باشد؛ `kv` در حالت `sqlite` از همان مسیر می‌گذرد.

## ۵. پذیرش فاز (اثبات اجرا)

- `status` با `backend = "jsonl"`: یادداشت skip + سرویس از `storage-jsonl`.
- `status` با `backend = "sqlite"`: `storage-sqlite started` و
  `service storage <- storage-sqlite`؛ وابستگان (مثل `agent`) بالا می‌آیند.
- `kv set` در یک فرآیند و `kv get`/`kv del` در فرآیندی جداگانه: داده در
  `storage.sqlite` پایدار است (WAL، فایل‌ها در `.gitignore`).
- ۳ تست پروتکل جدید برای `kv.del` و ۳ تست CLI جدید (e2e sqlite، عدم وجود
  ارائه‌دهنده = خطا، skip در jsonl) — همه سبز.

## ۶. وضعیت تست‌ها و کیفیت کد (به‌روزرسانی)

- ۱۴۷+ تست در `host`، `storage-sqlite` و `config` پاس؛ `clippy -D warnings`
  روی کل workspace تمیز؛ `fmt` اعمال شد.
- CI: job اصلی (fmt/clippy/test) موفق؛ شکست job اندروید همان مشکل شناخته‌شدهٔ
  زیرساخت `setup-android` روی ubuntu-26.04 است (`continue-on-error`).
