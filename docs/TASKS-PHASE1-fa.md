# دستور کار فاز ۱ (kernel نهایی) — انجام شد ✅

> **هدف:** تکمیل `kernel` طبق نقشه راه: نسخه‌بندی، حل وابستگی، capability،
> رویدادهای چرخهٔ عمر و **تست معماری** (هسته فقط رجیستری، بدون وابستگی سنگین).
>
> **وضعیت نهایی:** انجام شد. پیاده‌سازی اصلی در کامیت `fd91ea3`
> («registry-only kernel with services, capabilities, lifecycle and startup
> order») و CI با گارد در `835ba34` است. امروز این کد با ۲۴ تست یکپارچه در
> `crates/kernel/tests/registry.rs` و job «kernel stays registry-only» سبز است.

## چه چیزی ساخته شد

- **`crates/kernel` فقط رجیستری است** — `#![forbid(unsafe_code)]`، بدون I/O،
  بدون شبکه، بدون runtime و بدون crate داخلی:
  - `Registry`: `register` / `unregister` / `grant` / `load` / `start` /
    `stop` / `fail` / `provide` / `require` / `service` / `plugin` /
    `plugins` / `startup_order` / `drain_events`.
  - `PluginId` با اعتبارسنجی (حروف کوچک ASCII، رقم، `-`، `_`، `.`؛ حداکثر
    ۶۴ نویسه).
  - `Manifest` (`id`، `name`، `version`، `provides`، `requires`،
    `capabilities`؛ فیلدهای اختیاری `host_min`/`signature`/`sidecar` بعداً در
    فازهای ۲ و ۴ اضافه شدند) و `Capability` با parse/display سازگار با رشته
    (`log`، `kv`، `http:...`، `fs:...`، `secrets`، `process`).
  - حل وابستگی از روی مانیفست‌ها، تشخیص ارائه‌دهنده (نام + بازهٔ نسخه +
    اولویت نسخهٔ بالاتر) و ترتیب راه‌اندازی با تشخیص چرخه.
  - رویدادهای `LifecycleEvent`: `Registered`، `Granted`، `Loaded`،
    `Started`، `Stopped`، `Failed`، `ServiceProvided`.
- **تست معماری در CI** (job `kernel stays registry-only` در
  `.github/workflows/ci.yml`):
  1. `cargo tree -p kernel` نباید هیچ‌کدام از `tokio|reqwest|hyper|rusqlite|
     wasmtime|extism|axum|sqlx` را بیاورد؛
  2. هیچ‌کدام از این کلمات نباید در `crates/kernel/src` وجود داشته باشد.

## معیار پذیرش فاز ۱

- [x] نسخه‌بندی: `Version`/`VersionReq` در `provides`/`requires` و بازه‌ها
      در حل وابستگی.
- [x] حل وابستگی + تشخیص چرخه (`dependencies_are_resolved_from_manifests`،
      `startup_order_reports_cycles`).
- [x] capability: grant فقط برای چیزی که مانیفست خواسته
      (`capabilities_are_granted_only_if_requested`).
- [x] رویدادهای چرخهٔ عمر و انتقال‌های وضعیت (`lifecycle_transitions_are_enforced`).
- [x] تست معماری سبز در CI (هر دو گارد بالا).
- [x] روی `main` ادغام و push شده؛ آخرین اثبات: اجرای سبز
      [51525858352](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51525858352)
      (۲۴ تست `registry.rs` + job گارد).

## شواهد تست (نمونه)

`plugin_ids_are_validated`، `capabilities_round_trip_as_manifest_strings`،
`duplicate_plugins_are_rejected`، `services_are_looked_up_by_name_version_and_type`，
`a_service_can_only_be_claimed_once`، `startup_order_is_providers_first_and_deterministic`，
`unregister_removes_services_and_refuses_dependents`،
`manifests_parse_from_toml`، `old_manifests_parse_without_the_new_fields`.

## نکته برای ادامهٔ کار

هیچ تغییری در `kernel` نباید وابستگی سنگین به آن اضافه کند؛ اگر کدی به I/O،
شبکه یا runtime نیاز دارد، جای آن پلاگین است، نه هسته (این قاعده را همان job
CI نگه می‌دارد).
