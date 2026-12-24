# دستور کار فاز ۲ (host کامل) — انجام شد ✅

> **هدف:** طبق نقشه راه: loader، مانیفست TOML، نصب از پوشه/URL،
> enable/disable، rollback و لاگ — با معیار «**نصب/حذف یک پلاگین بدون بیلد
> host**».
>
> **وضعیت نهایی:** انجام شد. چهار بلوک اصلی در `main` با کامیت‌های
> `481fb1e` (امضای مانیفست)، `465eb4b` (history/rollback/doctor)،
> `37053d4` (enable/disable و آپدیت درجا) و `7ccdbd5` (installer) و mergeهای
> `4fdb0d6`، `44ffb6e`، `4dfdb77`، `dd85527` ادغام شده‌اند. همهٔ تست‌های
> مربوطه امروز در CI سبزند.

## چه چیزی ساخته شد

**۱. نصب (`crates/host/src/installer.rs`)**
- نصب از پوشه، `.zip`، `.tar.gz` و URL؛ جای‌گذاری اتمی (staging + swap)،
  `--overwrite` فقط با اصرار کاربر، کنترل `sha256` هم برای آرشیو هم برای
  پوشه، و مقاومت در برابر آرشیوهای مخرب (فرار از مسیر، backslash در zip،
  نبود `plugin.toml`).

**۲. امضای مانیفست (`crates/host/src/signing.rs` + `trust.rs`)**
- بایت‌های canonical (JSON کلید‌مرتب، بدون `signature`)، `host_min` و
  امضای ed25519 با کلید base64؛ راستی‌آزمایی **fail-closed** با trust store
  (`--trusted-keys`)؛ دستور `verify` در CLI.
- پوشش: `canonical_form_is_the_documented_json` دقیقاً رشتهٔ مستندات را
  assert می‌کند تا تغییر فرمت بی‌سروصدا وارد نشود.

**۳. چرخهٔ عمر دیسک (`ops.rs`، `history.rs`، `diagnostics.rs`)**
- `enable`/`disable` بدون حذف، آپدیت درجا با backup و حفظ پرچم enabled؛
  `history` (JSONL) و `rollback` با بازگردانی نسخه/نصب/تغییر وضعیت و توقف
  روی اولین خطا؛ `doctor` با گزارش یک‌خطی per issue و exit code درست.

**۴. CLI (`main.rs`)**
- دستورهای `status`، `events`، `list`، `installed`، `enable`/`disable`،
  `update --from`، `log`، `kv`، `verify`، `history`، `rollback`، `doctor`،
  `install`، `uninstall`.

## معیار پذیرش فاز ۲

- [x] نصب/حذف یک پلاگین بدون بیلد host (فقط فایل‌ها جابه‌جا می‌شوند).
- [x] مانیفست TOML با backward-compat (`old_manifests_parse_without_the_new_fields`).
- [x] امضا و `host_min` راستی‌آزمایی و fail-closed می‌شوند.
- [x] rollback بعد از update/uninstall/enable/disable کار می‌کند.
- [x] `cargo fmt --check`، `clippy -D warnings` و تست‌ها سبز؛ آخرین اثبات:
      اجرای [51525858352](https://github.com/leverpol9797/rust-ai-shop/actions/runs/51525858352).
- [x] روی `main` ادغام و push شده.

## شواهد تست (نمونه)

- installer (۱۷): `install_from_zip_at_root`، `crafted_archives_cannot_escape`،
  `archive_sha256_is_verified`، `install_from_url_with_a_local_http_server`،
  `failed_overwrite_keeps_the_existing_plugin`، `zip_backslash_entries_are_refused`.
- signing (۱۰): `signed_manifest_with_trusted_key_verifies`،
  `tampering_with_a_field_breaks_verification`، `unknown_key_is_refused`،
  `host_min_too_new_is_refused`، `signature_survives_toml_round_trip`.
- history (۹): `rollback_of_update_restores_the_previous_version`،
  `rollback_stops_at_the_first_failure`.
- diagnostics (۱۱): `dependency_cycle_is_reported`،
  `two_providers_of_one_service_conflict`، `host_min_is_compared_with_the_running_host`.
- CLI (۶): `rollback_undoes_and_records`، `doctor_fails_on_errors`.
- به‌روزرسانی (`host.rs`): `update_incompatible_with_a_dependent_is_rejected`،
  `update_recovers_an_interrupted_previous_copy`.
