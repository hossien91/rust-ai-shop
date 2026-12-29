//! # store-woo
//!
//! A WASM WooCommerce store plugin for rust-ai-shop.
//!
//! This plugin talks the WooCommerce REST API (`wc/v3`) and the WordPress
//! REST API (`wp/v2`) to a shop, exposing store-management tools to the
//! agent and (through the HTTP bridge) to a mobile UI. It implements the
//! REST calls directly using the host's HTTP capability, without requiring
//! tokio or any async runtime.
//!
//! ## Tools
//!
//! - `store.configure` — set the shop base URL (stored in KV)
//! - `store.tools.list` — list this plugin's tools
//! - `store.products.list` / `.get` / `.create` / `.update` / `.delete`
//! - `store.media.upload` — upload a product image through `wp/v2/media`
//! - `store.orders.list` / `.get` / `.create` / `.update`
//! - `store.inventory.update` — update a product's stock
//! - `store.categories.list`
//!
//! ## Capabilities
//!
//! - `log` — structured logging
//! - `kv` — shop base URL persistence
//! - `http:<host>` — REST access to the shop (operator-edited in plugin.toml)
//! - `secrets` — WooCommerce consumer key/secret

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, LogLevel, Plugin, PluginError, Tool, unsupported,
};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod challenge;

#[cfg(target_family = "wasm")]
mod abi;

/// Key under which the shop base URL is stored in the host KV.
pub const BASE_URL_KEY: &str = "store:base_url";
/// Secret name for the WooCommerce REST consumer key.
pub const CONSUMER_KEY_SECRET: &str = "wc_consumer_key";
/// Secret name for the WooCommerce REST consumer secret.
pub const CONSUMER_SECRET_SECRET: &str = "wc_consumer_secret";
/// Secret name for the WordPress username used by media uploads.
///
/// WordPress core only accepts application passwords on `wp/v2`; the
/// WooCommerce consumer key is rejected there with `invalid_username`.
pub const WP_USERNAME_SECRET: &str = "wp_username";
/// Secret name for the WordPress Application Password used by media uploads.
pub const WP_APP_PASSWORD_SECRET: &str = "wp_app_password";
/// Default `User-Agent`: a browser identity.
///
/// The shop sits behind a WAF that challenges unknown bot user-agents
/// (`ureq/…`) with an HTML page instead of the REST JSON, so the transport
/// speaks like a browser unless the operator overrides it.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                                  (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// Pages a `search` may scan (100 items per page, the WooCommerce maximum).
/// A shop bigger than this still lists and filters normally; the search
/// simply reports what it found in the first [`MAX_SEARCH_PAGES`] pages.
const MAX_SEARCH_PAGES: usize = 5;

/// Upper bound on the combinations `store.variations.generate` will create
/// in one call, so a typo in an attribute cannot spawn thousands of rows.
const MAX_VARIATION_COMBOS: usize = 100;

/// One tool this plugin exposes to the agent / host.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "store.configure",
        "Set the shop base URL used for every WooCommerce / WordPress REST call. \
         Input: {\"base_url\": \"https://shop.example.com\"}. Output: {\"configured\": true, \"base_url\": \"...\"}",
        r#"{"type":"object","properties":{"base_url":{"type":"string","description":"Shop base URL, e.g. https://shop.example.com"}},"required":["base_url"]}"#,
    ),
    Tool::with_schema(
        "store.settings",
        "Read the saved shop configuration for the settings page. Output: {\"configured\": bool, \"base_url\": \"...\", \"api\": \"wc/v3\", \"consumer_key_set\": bool, \"consumer_secret_set\": bool, \
         \"wp_username_set\": bool, \"wp_app_password_set\": bool, \"media_upload_ready\": bool}. The secrets themselves are never returned.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "store.test_connection",
        "Test the connection to the WooCommerce shop by fetching the system status. Input: {}. Output: {\"connected\": bool, \"store_name\": \"...\", \"wc_version\": \"...\", \"wp_media_ready\": bool, \"error\": \"...\"}.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "store.tools.list",
        "List the tools this plugin exposes. Output: {\"tools\": [...]} with name, description and input schema.",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "store.products.list",
        "List products from the shop. Input (all optional): {\"page\":1,\"per_page\":10,\"search\":\"...\",\"status\":\"publish\"}. \
         `search` matches the product name OR the SKU (the shop's own search only knows names, so this one scans locally). \
         Output: the WooCommerce products array plus pagination.",
        r#"{"type":"object","properties":{"page":{"type":"integer"},"per_page":{"type":"integer"},"search":{"type":"string"},"status":{"type":"string","enum":["publish","draft","pending","private"]}}}"#,
    ),
    Tool::with_schema(
        "store.products.get",
        "Get one product by id. Input: {\"id\":123}. Output: the product object.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.products.create",
        "Create a product. Input: {\"name\":\"...\",\"type\":\"simple\",\"regular_price\":\"990000\",\"status\":\"publish\",\"description\":\"...\",\"images\":[...],\"categories\":[...],\"tags\":[...],\"stock_quantity\":10}. Output: the created product.",
        r#"{"type":"object","properties":{"name":{"type":"string"},"type":{"type":"string"},"regular_price":{"type":"string"},"sale_price":{"type":"string"},"status":{"type":"string"},"description":{"type":"string"},"short_description":{"type":"string"},"sku":{"type":"string"},"images":{"type":"array"},"categories":{"type":"array"},"attributes":{"type":"array","description":"[{\"name\":\"Color\",\"options\":[\"Red\",\"Blue\"],\"variation\":true}] for variable products"},"tags":{"type":"array"},"stock_quantity":{"type":"integer"},"manage_stock":{"type":"boolean"},"stock_status":{"type":"string","enum":["instock","outofstock","onbackorder"]},"catalog_visibility":{"type":"string","enum":["visible","catalog","search","hidden"]}},"required":["name"]}"#,
    ),
    Tool::with_schema(
        "store.products.update",
        "Update an existing product. Input: {\"id\":123, ...fields to change}. Output: the updated product.",
        r#"{"type":"object","properties":{"id":{"type":"integer"},"name":{"type":"string"},"type":{"type":"string"},"regular_price":{"type":"string"},"sale_price":{"type":"string"},"status":{"type":"string"},"description":{"type":"string"},"short_description":{"type":"string"},"sku":{"type":"string"},"images":{"type":"array"},"categories":{"type":"array"},"attributes":{"type":"array"},"tags":{"type":"array"},"stock_quantity":{"type":"integer"},"manage_stock":{"type":"boolean"},"stock_status":{"type":"string","enum":["instock","outofstock","onbackorder"]},"catalog_visibility":{"type":"string","enum":["visible","catalog","search","hidden"]}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.products.delete",
        "Delete a product. Input: {\"id\":123}. Output: {\"deleted\":true,\"id\":123}.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.variations.list",
        "List the variations of a variable product. Input: {\"id\":123}. Output: the WooCommerce variations array.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.variations.generate",
        "Create every missing variation of a variable product from its `variation: true` \
         attributes (one call, one approval). Input: {\"id\":123}. \
         Output: {\"created\":n,\"total_combinations\":m}.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.variations.update",
        "Update one variation of a variable product (price, stock or image). \
         Input: {\"id\":123,\"variation_id\":456,\"regular_price\":\"990000\",\"stock_quantity\":5,\"image\":{\"id\":789}}. \
         Output: the updated variation.",
        r#"{"type":"object","properties":{"id":{"type":"integer"},"variation_id":{"type":"integer"},"regular_price":{"type":"string"},"sale_price":{"type":"string"},"sku":{"type":"string"},"status":{"type":"string"},"description":{"type":"string"},"stock_quantity":{"type":"integer"},"manage_stock":{"type":"boolean"},"stock_status":{"type":"string","enum":["instock","outofstock","onbackorder"]},"image":{"type":"object"}},"required":["id","variation_id"]}"#,
    ),
    Tool::with_schema(
        "store.media.upload",
        "Upload a product image to the WordPress media library and return its id / URL, \
         for the `images` array of a product. Input: {\"filename\":\"photo.jpg\",\
         \"mime_type\":\"image/jpeg\",\"data_base64\":\"<base64 of the file bytes>\"}. \
         Needs the WordPress username / Application Password from the store settings \
         (the WooCommerce consumer key is rejected on wp/v2). \
         Output: {\"id\":123,\"url\":\"...\"}.",
        r#"{"type":"object","properties":{"filename":{"type":"string"},"mime_type":{"type":"string"},"data_base64":{"type":"string"}},"required":["filename","mime_type","data_base64"]}"#,
    ),
    Tool::with_schema(
        "store.orders.list",
        "List orders. Input (all optional): {\"page\":1,\"per_page\":10,\"status\":\"processing\",\"search\":\"...\"}. \
         `search` matches the order number, the order id, or the customer's name, phone or email. \
         Output: the WooCommerce orders array plus pagination.",
        r#"{"type":"object","properties":{"page":{"type":"integer"},"per_page":{"type":"integer"},"status":{"type":"string"},"search":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "store.orders.get",
        "Get one order by id. Input: {\"id\":456}. Output: the order object.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.orders.create",
        "Create an order manually (phone / in-person sale). Input (any of): \
         {\"line_items\":[{\"product_id\":1,\"quantity\":2}],\"billing\":{...},\
         \"shipping\":{...},\"customer_note\":\"...\",\"payment_method\":\"bacs\",\
         \"payment_method_title\":\"...\",\"status\":\"pending\",\"currency\":\"...\"}. \
         Output: the created order.",
        r#"{"type":"object","properties":{"line_items":{"type":"array"},"billing":{"type":"object"},"shipping":{"type":"object"},"customer_note":{"type":"string"},"payment_method":{"type":"string"},"payment_method_title":{"type":"string"},"status":{"type":"string"},"currency":{"type":"string"}}"#,
    ),
    Tool::with_schema(
        "store.orders.update",
        "Update an order (e.g. its status or its lines). Input: {\"id\":456,\"status\":\"completed\"}. Output: the updated order.",
        r#"{"type":"object","properties":{"id":{"type":"integer"},"status":{"type":"string"},"currency":{"type":"string"},"customer_note":{"type":"string"},"line_items":{"type":"array"},"billing":{"type":"object"},"shipping":{"type":"object"},"payment_method":{"type":"string"},"payment_method_title":{"type":"string"},"coupon_lines":{"type":"array"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.inventory.update",
        "Update a product's stock. Input: {\"id\":123,\"quantity\":50,\"stock_status\":\"instock\"}. Output: the updated product stock fields.",
        r#"{"type":"object","properties":{"id":{"type":"integer"},"quantity":{"type":"integer"},"stock_status":{"type":"string","enum":["instock","outofstock","onbackorder"]}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.categories.list",
        "List product categories. Output: the WooCommerce categories array.",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "store.customers.list",
        "List customers. Input (all optional): {\"page\":1,\"per_page\":20,\"status\":\"active\"}. Output: the WooCommerce customers array.",
        r#"{"type":"object","properties":{"page":{"type":"integer"},"per_page":{"type":"integer"},"status":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "store.customers.get",
        "Get one customer by id. Input: {\"id\":123}. Output: the customer object.",
        r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "store.coupons.list",
        "List coupons. Input (all optional): {\"page\":1,\"per_page\":20,\"status\":\"active\"}. Output: the WooCommerce coupons array.",
        r#"{"type":"object","properties":{"page":{"type":"integer"},"per_page":{"type":"integer"},"status":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "store.coupons.get",
        "Get one coupon by code. Input: {\"code\":\"SUMMER20\"}. Output: the coupon object.",
        r#"{"type":"object","properties":{"code":{"type":"string"}}}"#,
    ),
];

/// The shop configuration persisted in the host KV.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ShopConfig {
    /// The shop base URL, e.g. `https://shop.example.com`.
    base_url: String,
}

impl<C: Context> StoreWooPlugin<C> {
    /// The shop base URL, or an error telling the caller to configure first.
    fn base_url(&mut self) -> Result<String, PluginError> {
        let bytes = self
            .context
            .kv_get(BASE_URL_KEY)
            .map_err(|e| {
                PluginError::invalid_input("store.configure", format!("kv_get failed: {e}"))
            })?
            .filter(|b| !b.is_empty())
            .ok_or_else(|| {
                PluginError::invalid_input(
                    "store",
                    "shop is not configured; call store.configure with {\"base_url\":...} first",
                )
            })?;
        let config: ShopConfig = serde_json::from_slice(&bytes).map_err(|e| {
            PluginError::invalid_input(
                "store.configure",
                format!("stored shop config is not valid JSON: {e}"),
            )
        })?;
        Ok(config.base_url)
    }

    /// Build the WooCommerce Basic auth header from the consumer key/secret
    /// secrets. The secret values never leave this function beyond the header.
    fn basic_auth(&mut self) -> Result<String, PluginError> {
        let key = self.context.secret(CONSUMER_KEY_SECRET).map_err(|e| {
            PluginError::invalid_input("store", format!("reading wc_consumer_key: {e}"))
        })?;
        let secret = self.context.secret(CONSUMER_SECRET_SECRET).map_err(|e| {
            PluginError::invalid_input("store", format!("reading wc_consumer_secret: {e}"))
        })?;
        if key.is_empty() || secret.is_empty() {
            return Err(PluginError::invalid_input(
                "store",
                "wc_consumer_key / wc_consumer_secret are empty; set them in the host secrets",
            ));
        }
        let combined = format!(
            "{}:{}",
            String::from_utf8_lossy(key.expose()),
            String::from_utf8_lossy(secret.expose())
        );
        Ok(format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                combined.as_bytes()
            )
        ))
    }

    /// Whether a named secret exists and holds a value.
    ///
    /// The settings page draws a field as `تنظیم‌شده` from this alone, so an
    /// empty Keystore entry must count as "not set" the same way
    /// [`Self::basic_auth`] treats it.
    fn secret_present(&mut self, name: &str) -> bool {
        self.context
            .secret(name)
            .map(|value| !value.expose().is_empty())
            .unwrap_or(false)
    }

    /// Build the Basic auth header WordPress accepts on `wp/v2`.
    ///
    /// The consumer key/secret only work on `wc/*` routes — WordPress core
    /// answers `invalid_username` to them — so uploading to the media
    /// library needs a real username plus an Application Password. Both
    /// values come from the host secrets and, like [`Self::basic_auth`],
    /// never leave this function beyond the header itself.
    fn wp_basic_auth(&mut self) -> Result<String, PluginError> {
        let username = self.context.secret(WP_USERNAME_SECRET).map_err(|e| {
            PluginError::invalid_input("store", format!("reading wp_username: {e}"))
        })?;
        let password = self.context.secret(WP_APP_PASSWORD_SECRET).map_err(|e| {
            PluginError::invalid_input("store", format!("reading wp_app_password: {e}"))
        })?;
        let username = String::from_utf8_lossy(username.expose())
            .trim()
            .to_string();
        // An Application Password is grouped as `xxxx xxxx xxxx xxxx`; the
        // groups are part of the value, only the outer padding is not.
        let password = String::from_utf8_lossy(password.expose())
            .trim()
            .to_string();
        if username.is_empty() || password.is_empty() {
            return Err(PluginError::invalid_input(
                "store.media.upload",
                "wp_username / wp_app_password are not set; create a WordPress \
                 Application Password (Users → Profile → Application Passwords) \
                 and enter both in the store settings",
            ));
        }
        let combined = format!("{username}:{password}");
        Ok(format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                combined.as_bytes()
            )
        ))
    }

    /// One WooCommerce / WordPress REST request. `path` is relative to
    /// `{base_url}/wp-json/wc/v3/` (or `wp/v2/` when `wordpress` is true).
    /// The optional `body` is sent as JSON; everything else — URL, auth,
    /// anti-bot replay, error mapping — is shared with [`Self::woo_request_bytes`].
    fn woo_request(
        &mut self,
        method: HttpMethod,
        path: &str,
        wordpress: bool,
        body: Option<&Value>,
    ) -> Result<Value, PluginError> {
        let body_bytes =
            body.map(serde_json::to_vec)
                .transpose()
                .map_err(|e| PluginError::Host {
                    operation: "http",
                    message: format!("encoding the request body: {e}"),
                })?;
        let body_slice = body_bytes.as_deref().unwrap_or(&[]);
        self.woo_request_bytes(
            method,
            path,
            wordpress,
            "application/json",
            &[],
            body_slice,
            None,
        )
    }

    /// One WooCommerce / WordPress REST request carrying raw bytes.
    ///
    /// The WordPress media endpoint takes the file itself rather than JSON,
    /// so the content type and the extra headers (the image's
    /// `Content-Disposition`) come from the caller while the URL building,
    /// Basic auth and the anti-bot replay stay in one place. `auth`
    /// overrides the WooCommerce consumer credentials — `wp/v2` needs the
    /// WordPress username / Application Password instead.
    // The parameters mirror one HTTP request; a struct would only add
    // ceremony to a function every call site spells out inline.
    #[allow(clippy::too_many_arguments)]
    fn woo_request_bytes(
        &mut self,
        method: HttpMethod,
        path: &str,
        wordpress: bool,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        body: &[u8],
        auth: Option<&str>,
    ) -> Result<Value, PluginError> {
        let base = self.base_url()?;
        let api = if wordpress { "wp/v2" } else { "wc/v3" };
        let url = format!(
            "{}/wp-json/{api}/{}",
            base.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let fallback_auth;
        let auth = match auth {
            Some(provided) => provided,
            None => {
                fallback_auth = self.basic_auth()?;
                fallback_auth.as_str()
            }
        };
        let mut headers = vec![
            ("Authorization", auth),
            ("Content-Type", content_type),
            ("Accept", "application/json"),
            ("User-Agent", BROWSER_USER_AGENT),
        ];
        headers.extend_from_slice(extra_headers);
        let request = HttpRequest {
            method,
            url: &url,
            headers: &headers,
            body,
        };
        let mut response = self.context.http(request).map_err(|e| PluginError::Host {
            operation: "http",
            message: format!("REST call to {url} failed: {e}"),
        })?;

        // Some shops sit behind a JavaScript anti-bot challenge: the first
        // response is an HTML page instead of REST JSON. Detect it, solve the
        // AES challenge, and replay the request with the solved __test cookie.
        if challenge::is_anti_bot_challenge(&response.body) {
            let html = String::from_utf8_lossy(&response.body);
            let cookie =
                challenge::solve_anti_bot_challenge(&html).ok_or_else(|| PluginError::Host {
                    operation: "http",
                    message: "the shop returned an anti-bot challenge that could not be solved"
                        .to_string(),
                })?;
            let cookie_header = format!("__test={cookie}");
            // A fresh list so the cookie reference cannot outlive the header
            // vector that carries it into the replayed request.
            let mut retry_headers = headers.clone();
            retry_headers.push(("Cookie", cookie_header.as_str()));
            let retry_request = HttpRequest {
                method,
                url: &url,
                headers: &retry_headers,
                body,
            };
            response = self
                .context
                .http(retry_request)
                .map_err(|e| PluginError::Host {
                    operation: "http",
                    message: format!(
                        "REST call to {url} failed after solving the anti-bot challenge: {e}"
                    ),
                })?;
        }

        let value: Value =
            serde_json::from_slice(&response.body).map_err(|e| PluginError::Host {
                operation: "http",
                message: format!(
                    "the shop returned a non-JSON body (status {}): {e}; body begins: {}",
                    response.status,
                    String::from_utf8_lossy(&response.body[..response.body.len().min(240)])
                ),
            })?;
        if !(200..300).contains(&response.status) {
            let code = value
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("woocommerce_error");
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(PluginError::Host {
                operation: "http",
                message: format!("shop returned {} ({code}): {message}", response.status),
            });
        }
        Ok(value)
    }

    /// Percent-encode a query value (minimal: space and a few reserved chars).
    fn encode(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for byte in value.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(byte as char)
                }
                b' ' => out.push_str("%20"),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    }

    /// Page through a collection endpoint and collect the items `keep`
    /// accepts. The request's `status` filter is preserved; `page` /
    /// `per_page` belong to the scan itself (100 per page, the WooCommerce
    /// maximum), and the scan stops at [`MAX_SEARCH_PAGES`] pages or at the
    /// first short page.
    fn scan_pages(
        &mut self,
        resource: &str,
        request: &Value,
        keep: impl Fn(&Value) -> bool,
    ) -> Result<Vec<Value>, PluginError> {
        let mut out = Vec::new();
        for page in 1..=MAX_SEARCH_PAGES {
            let mut query = format!("page={page}&per_page=100");
            if let Some(status) = request.get("status").and_then(Value::as_str) {
                query.push_str(&format!("&status={}", Self::encode(status)));
            }
            let value =
                self.woo_request(HttpMethod::Get, &format!("{resource}?{query}"), false, None)?;
            let Some(items) = value.as_array() else {
                break;
            };
            let batch = items.len();
            for item in items {
                if keep(item) {
                    out.push(item.clone());
                }
            }
            if batch < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// Build a query string from optional page / per_page / search / status.
    fn list_query(request: &Value) -> String {
        let mut parts = Vec::new();
        if let Some(page) = request.get("page").and_then(Value::as_u64) {
            parts.push(format!("page={page}"));
        }
        if let Some(per_page) = request.get("per_page").and_then(Value::as_u64) {
            parts.push(format!("per_page={per_page}"));
        }
        if let Some(search) = request.get("search").and_then(Value::as_str) {
            parts.push(format!("search={}", Self::encode(search)));
        }
        if let Some(status) = request.get("status").and_then(Value::as_str) {
            parts.push(format!("status={}", Self::encode(status)));
        }
        parts.join("&")
    }

    /// Parse a JSON tool input, or a typed invalid-input error.
    fn parse(input: &[u8], tool: &'static str) -> Result<Value, PluginError> {
        serde_json::from_slice(input)
            .map_err(|e| PluginError::invalid_input(tool, format!("expected a JSON object: {e}")))
    }

    /// Extract a required integer `id` field.
    fn require_id(request: &Value, tool: &'static str) -> Result<i64, PluginError> {
        request
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| PluginError::invalid_input(tool, "missing required `id`"))
    }

    /// Dispatch one tool call to the appropriate handler.
    fn dispatch(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "store.configure" => self.configure(input),
            "store.settings" => self.settings(input),
            "store.test_connection" => self.test_connection(),
            "store.tools.list" => self.tools_list(),
            "store.products.list" => self.products_list(input),
            "store.products.get" => self.products_get(input),
            "store.products.create" => self.products_create(input),
            "store.products.update" => self.products_update(input),
            "store.products.delete" => self.products_delete(input),
            "store.media.upload" => self.media_upload(input),
            "store.orders.list" => self.orders_list(input),
            "store.orders.get" => self.orders_get(input),
            "store.orders.create" => self.orders_create(input),
            "store.orders.update" => self.orders_update(input),
            "store.inventory.update" => self.inventory_update(input),
            "store.categories.list" => self.categories_list(),
            "store.variations.list" => self.variations_list(input),
            "store.variations.generate" => self.variations_generate(input),
            "store.variations.update" => self.variations_update(input),
            "store.customers.list" => self.customers_list(input),
            "store.customers.get" => self.customers_get(input),
            "store.coupons.list" => self.coupons_list(input),
            "store.coupons.get" => self.coupons_get(input),
            other => Err(unsupported(other)),
        }
    }

    /// Set the shop base URL.
    fn configure(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.configure")?;
        let base = request
            .get("base_url")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_input("store.configure", "missing `base_url`"))?;
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(PluginError::invalid_input(
                "store.configure",
                "`base_url` must start with http:// or https://",
            ));
        }
        let config = ShopConfig {
            base_url: base.to_string(),
        };
        let json = serde_json::to_string(&config).map_err(|e| PluginError::Host {
            operation: "store.configure",
            message: format!("serialize config: {e}"),
        })?;
        self.context
            .kv_set(BASE_URL_KEY, json.as_bytes())
            .map_err(|e| PluginError::Host {
                operation: "store.configure",
                message: format!("kv_set failed: {e}"),
            })?;
        Ok(serde_json::to_vec(&json!({
            "configured": true,
            "base_url": config.base_url,
        }))
        .unwrap_or_default())
    }

    /// The saved shop configuration, for the settings page.
    ///
    /// `store.configure` only writes, so without this the page would have
    /// nothing to show in its own fields. Each secret reports whether it is
    /// *present* and never its value — the page draws `••••••••` and the
    /// key stays in the Keystore where the plugin reads it from.
    pub fn settings(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let base_url = self.base_url().unwrap_or_default();
        let consumer_key = self.secret_present(CONSUMER_KEY_SECRET);
        let consumer_secret = self.secret_present(CONSUMER_SECRET_SECRET);
        let wp_username = self.secret_present(WP_USERNAME_SECRET);
        let wp_app_password = self.secret_present(WP_APP_PASSWORD_SECRET);
        serde_json::to_vec(&json!({
            "configured": !base_url.is_empty(),
            "base_url": base_url,
            "api": "wc/v3",
            "consumer_key_set": consumer_key,
            "consumer_secret_set": consumer_secret,
            "wp_username_set": wp_username,
            "wp_app_password_set": wp_app_password,
            // Media uploads need both WordPress credentials present.
            "media_upload_ready": wp_username && wp_app_password,
            // Where the shell must write each value: the key goes straight
            // to the Keystore and never crosses the local HTTP bridge, so
            // the UI has to be told the entry name rather than guess it.
            "secrets": {
                "consumer_key": CONSUMER_KEY_SECRET,
                "consumer_secret": CONSUMER_SECRET_SECRET,
                "wp_username": WP_USERNAME_SECRET,
                "wp_app_password": WP_APP_PASSWORD_SECRET,
            },
        }))
        .map_err(|error| PluginError::Host {
            operation: "store.settings",
            message: format!("serialize settings: {error}"),
        })
    }

    /// Test the connection to the WooCommerce shop.
    ///
    /// Makes a lightweight GET request to the system status endpoint to
    /// verify that the base URL is reachable and the consumer key/secret
    /// are valid. Returns a structured result the UI can display.
    fn test_connection(&mut self) -> Result<Vec<u8>, PluginError> {
        let base_url = match self.base_url() {
            Ok(url) => url,
            Err(e) => {
                return Ok(serde_json::to_vec(&json!({
                    "connected": false,
                    "error": format!("shop not configured: {e}"),
                }))
                .unwrap_or_default());
            }
        };

        if base_url.is_empty() {
            return Ok(serde_json::to_vec(&json!({
                "connected": false,
                "error": "shop not configured; set the base URL first",
            }))
            .unwrap_or_default());
        }

        // Check that secrets are present before attempting the request.
        let has_key = self.secret_present(CONSUMER_KEY_SECRET);
        let has_secret = self.secret_present(CONSUMER_SECRET_SECRET);
        if !has_key || !has_secret {
            return Ok(serde_json::to_vec(&json!({
                "connected": false,
                "error": "consumer key/secret not set; enter them in the settings",
            }))
            .unwrap_or_default());
        }
        // Whether `store.media.upload` can authenticate: WordPress only
        // accepts the username / Application Password pair on `wp/v2`.
        let wp_media_ready =
            self.secret_present(WP_USERNAME_SECRET) && self.secret_present(WP_APP_PASSWORD_SECRET);

        // Make a lightweight request to the system status endpoint.
        match self.woo_request(HttpMethod::Get, "system_status", false, None) {
            Ok(status) => {
                let store_name = status
                    .get("environment")
                    .and_then(|env| env.get("store_name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let wc_version = status
                    .get("environment")
                    .and_then(|env| env.get("version"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                Ok(serde_json::to_vec(&json!({
                    "connected": true,
                    "store_name": store_name,
                    "wc_version": wc_version,
                    "wp_media_ready": wp_media_ready,
                }))
                .unwrap_or_default())
            }
            Err(e) => Ok(serde_json::to_vec(&json!({
                "connected": false,
                "error": format!("connection failed: {e}"),
            }))
            .unwrap_or_default()),
        }
    }

    /// List this plugin's tools.
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        Ok(serde_json::to_vec(&json!({ "tools": tools })).unwrap_or_default())
    }

    /// List products.
    fn products_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.products.list")?;
        // With `search`, page through the shop locally and match name OR
        // SKU: WooCommerce's own `search` only looks at the title, so
        // typing an SKU used to find nothing.
        if let Some(term) = request.get("search").and_then(Value::as_str) {
            let term = term.trim().to_lowercase();
            if !term.is_empty() {
                let matches = self.scan_pages("products", &request, |product| {
                    let name = product
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    let sku = product
                        .get("sku")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    name.contains(&term) || sku.contains(&term)
                })?;
                return Ok(serde_json::to_vec(&Value::Array(matches)).unwrap_or_default());
            }
        }
        let query = Self::list_query(&request);
        let path = if query.is_empty() {
            "products".to_string()
        } else {
            format!("products?{query}")
        };
        let value = self.woo_request(HttpMethod::Get, &path, false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Get one product.
    fn products_get(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.products.get")?;
        let id = Self::require_id(&request, "store.products.get")?;
        let value = self.woo_request(HttpMethod::Get, &format!("products/{id}"), false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Create a product.
    fn products_create(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.products.create")?;
        let name = request
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_input("store.products.create", "missing `name`"))?;
        let mut body = json!({ "name": name });
        copy_fields(&request, &mut body, PRODUCT_FIELDS);
        let value = self.woo_request(HttpMethod::Post, "products", false, Some(&body))?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Update a product.
    fn products_update(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.products.update")?;
        let id = Self::require_id(&request, "store.products.update")?;
        let mut body = json!({});
        copy_fields(&request, &mut body, PRODUCT_FIELDS);
        let value = self.woo_request(
            HttpMethod::Put,
            &format!("products/{id}"),
            false,
            Some(&body),
        )?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Delete a product.
    fn products_delete(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.products.delete")?;
        let id = Self::require_id(&request, "store.products.delete")?;
        let value = self.woo_request(HttpMethod::Delete, &format!("products/{id}"), false, None)?;
        // WooCommerce returns the deleted product; surface a simple confirmation.
        let deleted = value.get("id").and_then(Value::as_i64).unwrap_or(id);
        Ok(serde_json::to_vec(&json!({ "deleted": true, "id": deleted })).unwrap_or_default())
    }

    /// Upload an image to the WordPress media library.
    ///
    /// The WooCommerce product endpoint only accepts references
    /// (`{"id": …}`), never the bytes themselves, so a photo has to become a
    /// media item first and only then can it be attached to a product.
    fn media_upload(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.media.upload")?;
        let filename = request
            .get("filename")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                PluginError::invalid_input("store.media.upload", "missing `filename`")
            })?;
        let mime_type = request
            .get("mime_type")
            .and_then(Value::as_str)
            .filter(|mime| !mime.is_empty())
            .ok_or_else(|| {
                PluginError::invalid_input("store.media.upload", "missing `mime_type`")
            })?;
        let data = request
            .get("data_base64")
            .and_then(Value::as_str)
            .filter(|encoded| !encoded.is_empty())
            .ok_or_else(|| {
                PluginError::invalid_input("store.media.upload", "missing `data_base64`")
            })?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
            .map_err(|e| {
                PluginError::invalid_input(
                    "store.media.upload",
                    format!("`data_base64` is not valid base64: {e}"),
                )
            })?;
        // The filename rides inside one header value, so quotes and newlines
        // would cut it open; an upload name never legitimately holds them.
        let safe_name: String = filename
            .chars()
            .map(|c| {
                if matches!(c, '"' | '\r' | '\n') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let disposition = format!("attachment; filename=\"{safe_name}\"");
        let extra = [("Content-Disposition", disposition.as_str())];
        // `wp/v2` rejects the WooCommerce consumer key with
        // `invalid_username`, so this one call authenticates as WordPress
        // with the username / Application Password from the settings.
        let auth = self.wp_basic_auth()?;
        // Raw bytes, not JSON: `wp/v2/media` reads the body as the file.
        let value = self.woo_request_bytes(
            HttpMethod::Post,
            "media",
            true,
            mime_type,
            &extra,
            &bytes,
            Some(&auth),
        )?;
        let id = value.get("id").and_then(Value::as_i64).unwrap_or_default();
        let url = value
            .get("source_url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(serde_json::to_vec(&json!({ "id": id, "url": url })).unwrap_or_default())
    }

    /// List orders.
    fn orders_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.orders.list")?;
        // With `search`, scan locally and match order number, id, or the
        // customer's name / phone / email — WooCommerce's own `search` does
        // not reliably cover the billing phone.
        if let Some(term) = request.get("search").and_then(Value::as_str) {
            let term = term.trim().to_lowercase();
            if !term.is_empty() {
                let matches = self.scan_pages("orders", &request, |order| {
                    let number = order
                        .get("number")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    let id = order.get("id").map(|v| v.to_string()).unwrap_or_default();
                    let billing = order.get("billing");
                    let field = |key: &str| {
                        billing
                            .and_then(|b| b.get(key))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_lowercase()
                    };
                    number.contains(&term)
                        || id.contains(&term)
                        || field("first_name").contains(&term)
                        || field("last_name").contains(&term)
                        || field("phone").contains(&term)
                        || field("email").contains(&term)
                })?;
                return Ok(serde_json::to_vec(&Value::Array(matches)).unwrap_or_default());
            }
        }
        let query = Self::list_query(&request);
        let path = if query.is_empty() {
            "orders".to_string()
        } else {
            format!("orders?{query}")
        };
        let value = self.woo_request(HttpMethod::Get, &path, false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Get one order.
    fn orders_get(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.orders.get")?;
        let id = Self::require_id(&request, "store.orders.get")?;
        let value = self.woo_request(HttpMethod::Get, &format!("orders/{id}"), false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Create an order manually — a phone or in-person sale that never went
    /// through the checkout, so it has no order id to update afterwards.
    fn orders_create(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.orders.create")?;
        // The same whitelist as an update: an order's shape is identical
        // whether it is posted for the first time or edited later.
        let mut body = json!({});
        copy_fields(&request, &mut body, ORDER_FIELDS);
        // WooCommerce would accept an order with nothing in it, but it could
        // never be paid for; refuse rather than create that dead record.
        if body
            .as_object()
            .map(|fields| fields.is_empty())
            .unwrap_or(true)
        {
            return Err(PluginError::invalid_input(
                "store.orders.create",
                "no order fields given; pass at least one of line_items, billing, shipping, \
                 customer_note, payment_method, payment_method_title, status or currency",
            ));
        }
        let value = self.woo_request(HttpMethod::Post, "orders", false, Some(&body))?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Update an order (e.g. status).
    fn orders_update(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.orders.update")?;
        let id = Self::require_id(&request, "store.orders.update")?;
        let mut body = json!({});
        copy_fields(&request, &mut body, ORDER_FIELDS);
        let value =
            self.woo_request(HttpMethod::Put, &format!("orders/{id}"), false, Some(&body))?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Update a product's stock.
    fn inventory_update(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.inventory.update")?;
        let id = Self::require_id(&request, "store.inventory.update")?;
        let mut body = json!({});
        if let Some(quantity) = request.get("quantity") {
            body["quantity"] = quantity.clone();
            body["stock_quantity"] = quantity.clone();
        }
        if let Some(status) = request.get("stock_status") {
            body["stock_status"] = status.clone();
        }
        let value = self.woo_request(
            HttpMethod::Put,
            &format!("products/{id}"),
            false,
            Some(&body),
        )?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// List product categories.
    fn categories_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let value = self.woo_request(HttpMethod::Get, "products/categories", false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// List the variations of a variable product.
    fn variations_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.variations.list")?;
        let id = Self::require_id(&request, "store.variations.list")?;
        let value = self.woo_request(
            HttpMethod::Get,
            &format!("products/{id}/variations?per_page=100"),
            false,
            None,
        )?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Create every missing variation of a variable product in one call.
    ///
    /// Reads the product's `variation: true` attributes, builds the
    /// cartesian product of their options, and POSTs one variation per
    /// combination that does not exist yet — so the whole "generate"
    /// step of the product form needs a single approval instead of one
    /// per row. Prices and stock are set afterwards with
    /// `store.variations.update`.
    fn variations_generate(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.variations.generate")?;
        let id = Self::require_id(&request, "store.variations.generate")?;
        let product = self.woo_request(HttpMethod::Get, &format!("products/{id}"), false, None)?;
        let attributes: Vec<(String, Vec<String>)> = product
            .get("attributes")
            .and_then(Value::as_array)
            .map(|attrs| {
                attrs
                    .iter()
                    .filter(|attribute| {
                        attribute
                            .get("variation")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    })
                    .filter_map(|attribute| {
                        let name = attribute.get("name")?.as_str()?.to_string();
                        let options: Vec<String> = attribute
                            .get("options")?
                            .as_array()?
                            .iter()
                            .filter_map(|option| option.as_str().map(str::to_string))
                            .collect();
                        if options.is_empty() {
                            None
                        } else {
                            Some((name, options))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if attributes.is_empty() {
            return Err(PluginError::invalid_input(
                "store.variations.generate",
                "no variation attributes on this product; set `type` to \"variable\" and give \
                 an attribute `variation: true` with its options first",
            ));
        }

        // The cartesian product of the option lists.
        let mut combos: Vec<Vec<(String, String)>> = vec![Vec::new()];
        for (name, options) in &attributes {
            if combos.len() * options.len() > MAX_VARIATION_COMBOS {
                return Err(PluginError::invalid_input(
                    "store.variations.generate",
                    format!(
                        "more than {MAX_VARIATION_COMBOS} combinations; split the product \
                         into smaller ones"
                    ),
                ));
            }
            let mut next = Vec::with_capacity(combos.len() * options.len());
            for prefix in &combos {
                for option in options {
                    let mut row = prefix.clone();
                    row.push((name.clone(), option.clone()));
                    next.push(row);
                }
            }
            combos = next;
        }

        // Existing variations, keyed by their sorted attribute pairs, so
        // re-running generate only adds what is missing.
        let existing = self.woo_request(
            HttpMethod::Get,
            &format!("products/{id}/variations?per_page=100"),
            false,
            None,
        )?;
        let have: Vec<String> = existing
            .as_array()
            .map(|variations| {
                variations
                    .iter()
                    .filter_map(|variation| {
                        let attrs = variation.get("attributes")?.as_array()?;
                        let mut parts: Vec<String> = attrs
                            .iter()
                            .filter_map(|attribute| {
                                Some(format!(
                                    "{}={}",
                                    attribute.get("name")?.as_str()?,
                                    attribute.get("option")?.as_str()?
                                ))
                            })
                            .collect();
                        parts.sort();
                        Some(parts.join("|"))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut created = 0usize;
        for combo in &combos {
            let mut parts: Vec<String> = combo
                .iter()
                .map(|(name, option)| format!("{name}={option}"))
                .collect();
            parts.sort();
            if have.contains(&parts.join("|")) {
                continue;
            }
            let body = json!({
                "status": "publish",
                "attributes": combo
                    .iter()
                    .map(|(name, option)| json!({ "name": name, "option": option }))
                    .collect::<Vec<_>>(),
            });
            self.woo_request(
                HttpMethod::Post,
                &format!("products/{id}/variations"),
                false,
                Some(&body),
            )?;
            created += 1;
        }

        Ok(serde_json::to_vec(&json!({
            "created": created,
            "total_combinations": combos.len(),
        }))
        .unwrap_or_default())
    }

    /// Update one variation (price, stock, image, …).
    fn variations_update(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.variations.update")?;
        let id = Self::require_id(&request, "store.variations.update")?;
        let variation_id = request
            .get("variation_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                PluginError::invalid_input("store.variations.update", "missing `variation_id`")
            })?;
        let mut body = json!({});
        copy_fields(&request, &mut body, VARIATION_FIELDS);
        // A variation's image is `{"id": …}`, passed through as-is.
        if let Some(image) = request.get("image") {
            body["image"] = image.clone();
        }
        if body.as_object().map(|f| f.is_empty()).unwrap_or(true) {
            return Err(PluginError::invalid_input(
                "store.variations.update",
                "no fields to update; pass at least one of regular_price, sale_price, \
                 stock_quantity, stock_status, status or image",
            ));
        }
        let value = self.woo_request(
            HttpMethod::Put,
            &format!("products/{id}/variations/{variation_id}"),
            false,
            Some(&body),
        )?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// List customers (page / per_page / status passthrough).
    fn customers_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.customers.list")?;
        let query = Self::list_query(&request);
        let path = if query.is_empty() {
            "customers".to_string()
        } else {
            format!("customers?{query}")
        };
        let value = self.woo_request(HttpMethod::Get, &path, false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Get one customer by id.
    fn customers_get(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.customers.get")?;
        let id = Self::require_id(&request, "store.customers.get")?;
        let value = self.woo_request(HttpMethod::Get, &format!("customers/{id}"), false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// List coupons (page / per_page / status passthrough).
    fn coupons_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.coupons.list")?;
        let query = Self::list_query(&request);
        let path = if query.is_empty() {
            "coupons".to_string()
        } else {
            format!("coupons?{query}")
        };
        let value = self.woo_request(HttpMethod::Get, &path, false, None)?;
        Ok(serde_json::to_vec(&value).unwrap_or_default())
    }

    /// Get one coupon by its code (WooCommerce answers with an array).
    fn coupons_get(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = Self::parse(input, "store.coupons.get")?;
        let code = request
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| !code.is_empty())
            .ok_or_else(|| PluginError::invalid_input("store.coupons.get", "missing `code`"))?;
        let value = self.woo_request(
            HttpMethod::Get,
            &format!("coupons?code={}", Self::encode(code)),
            false,
            None,
        )?;
        match value.as_array().and_then(|coupons| coupons.first()) {
            Some(coupon) => Ok(serde_json::to_vec(coupon).unwrap_or_default()),
            None => Err(PluginError::Host {
                operation: "store.coupons.get",
                message: format!("no coupon with code `{code}`"),
            }),
        }
    }
}

/// Product fields copied from the input into the request body.
const PRODUCT_FIELDS: &[&str] = &[
    "name",
    "type",
    "regular_price",
    "sale_price",
    "status",
    "description",
    "short_description",
    "sku",
    "weight",
    "height",
    "width",
    "length",
    "images",
    "categories",
    "attributes",
    "tags",
    "stock_quantity",
    "manage_stock",
    "stock_status",
    "catalog_visibility",
];

/// Variation fields copied from the input into a variation request body.
const VARIATION_FIELDS: &[&str] = &[
    "regular_price",
    "sale_price",
    "sku",
    "name",
    "status",
    "description",
    "stock_quantity",
    "manage_stock",
    "stock_status",
];

/// Order fields copied from the input into the request body.
const ORDER_FIELDS: &[&str] = &[
    "status",
    "currency",
    "customer_note",
    "line_items",
    "billing",
    "shipping",
    "payment_method",
    "payment_method_title",
    "coupon_lines",
];

/// Copy `fields` from `from` into `into` when present.
fn copy_fields(from: &Value, into: &mut Value, fields: &[&str]) {
    let Value::Object(target) = into else {
        return;
    };
    for field in fields {
        if let Some(value) = from.get(*field) {
            target.insert((*field).to_string(), value.clone());
        }
    }
}

/// The WooCommerce store plugin.
pub struct StoreWooPlugin<C> {
    context: C,
}

impl<C> StoreWooPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

impl<C: Context> Plugin for StoreWooPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("store-woo").expect("`store-woo` is a valid plugin id"),
            name: "WooCommerce store".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            // The `store` role bridges to the service; another provider can take over.
            provides: [("store".to_owned(), Version::new(1, 0, 0))].into(),
            requires: [(
                "storage".to_owned(),
                VersionReq::parse("^1").expect("`^1` is a valid version requirement"),
            )]
            .into(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                // The operator edits this host in plugin.toml to match their
                // real shop; the host enforces it authoritatively.
                Capability::Http(vec!["*".to_string()]),
                Capability::Secrets,
                // The bridge owns the socket; this grants route registration.
                Capability::Listen(vec!["127.0.0.1:8080".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn routes(&self) -> Vec<plugin_sdk::Route> {
        vec![
            plugin_sdk::Route::new("GET", "/products", "store.products.list"),
            plugin_sdk::Route::new("GET", "/products/{id}", "store.products.get"),
            plugin_sdk::Route::new("POST", "/products", "store.products.create"),
            plugin_sdk::Route::new("PUT", "/products/{id}", "store.products.update"),
            plugin_sdk::Route::new("DELETE", "/products/{id}", "store.products.delete"),
            plugin_sdk::Route::new("GET", "/orders", "store.orders.list"),
            plugin_sdk::Route::new("GET", "/orders/{id}", "store.orders.get"),
            plugin_sdk::Route::new("PUT", "/orders/{id}", "store.orders.update"),
            plugin_sdk::Route::new("PUT", "/inventory/{id}", "store.inventory.update"),
            plugin_sdk::Route::new("GET", "/categories", "store.categories.list"),
        ]
    }

    fn on_load(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "store-woo plugin loaded")
    }

    fn on_start(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "store-woo plugin started")
    }

    fn on_stop(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "store-woo plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.dispatch(tool, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::Manifest;
    use plugin_sdk::{Context, HttpRequest, HttpResponse, PluginError};

    /// Verify that plugin.toml defines the same id / name / version /
    /// capabilities / provides as the in-code Manifest.
    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
            provides: std::collections::BTreeMap<String, String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = StoreWooPlugin::<TestContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let manifest_provides: std::collections::BTreeMap<String, String> = manifest
            .provides
            .iter()
            .map(|(name, version)| (name.clone(), version.to_string()))
            .collect();
        assert_eq!(file.provides, manifest_provides);
        let mut from_file = file.capabilities;
        from_file.sort();
        let mut from_manifest: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect();
        from_manifest.sort();
        assert_eq!(from_file, from_manifest);
    }

    /// A recorded request: method, url, headers, body.
    type RecordedRequest = (String, String, Vec<(String, String)>, Vec<u8>);

    /// A minimal test context: log + kv + http + secrets, with a fake KV and
    /// a canned WooCommerce response.
    struct TestContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        kv: Vec<(String, Vec<u8>)>,
        /// Canned response body for the next `http` call.
        response: Value,
        /// Recorded requests for assertions.
        requests: Vec<RecordedRequest>,
        /// When set, the WordPress credentials report as absent so the
        /// "not configured" path of `store.media.upload` can be tested.
        empty_wp_secrets: bool,
    }

    impl TestContext {
        fn new() -> Self {
            Self {
                capabilities: vec![
                    Capability::Log,
                    Capability::Kv,
                    Capability::Http(vec!["shop.example.com".to_string()]),
                    Capability::Secrets,
                ],
                logs: Vec::new(),
                kv: Vec::new(),
                response: json!([]),
                requests: Vec::new(),
                empty_wp_secrets: false,
            }
        }

        fn with_response(mut self, response: Value) -> Self {
            self.response = response;
            self
        }

        fn without_wp_secrets(mut self) -> Self {
            self.empty_wp_secrets = true;
            self
        }
    }

    impl Context for TestContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            Ok(self
                .kv
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone()))
        }

        fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)?;
            if let Some(idx) = self.kv.iter().position(|(k, _)| k == key) {
                self.kv[idx].1 = value.to_vec();
            } else {
                self.kv.push((key.to_string(), value.to_vec()));
            }
            Ok(())
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            self.require(&Capability::Http(vec!["shop.example.com".to_string()]))?;
            self.requests.push((
                format!("{:?}", request.method),
                request.url.to_string(),
                request
                    .headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                request.body.to_vec(),
            ));
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: serde_json::to_vec(&self.response).unwrap_or_default(),
            })
        }

        fn secret(&mut self, name: &str) -> Result<plugin_sdk::Secret, PluginError> {
            self.require(&Capability::Secrets)?;
            // Canned secrets for tests.
            let value = match name {
                "wc_consumer_key" => "ck_test_key",
                "wc_consumer_secret" => "cs_test_secret",
                "wp_username" | "wp_app_password" if self.empty_wp_secrets => "",
                "wp_username" => "shopadmin",
                // Grouped the way WordPress displays them; the groups are
                // part of the value and must survive into the header.
                "wp_app_password" => "abcd efgh ijkl mnop",
                _ => "",
            };
            Ok(plugin_sdk::Secret::new(value.as_bytes().to_vec()))
        }

        fn spawn(
            &mut self,
            _request: plugin_sdk::SpawnRequest<'_>,
        ) -> Result<plugin_sdk::SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not wired".to_string(),
            })
        }
    }

    #[test]
    fn configure_stores_base_url() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        let out = plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["configured"], true);
        assert_eq!(value["base_url"], "https://shop.example.com");
    }

    #[test]
    fn configure_rejects_bad_url() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        let err = plugin
            .call("store.configure", br#"{"base_url":"shop.example.com"}"#)
            .unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn tools_list_returns_every_tool() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        let out = plugin.call("store.tools.list", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        let tools = value["tools"].as_array().unwrap();
        assert_eq!(tools.len(), TOOLS.len());
    }

    #[test]
    fn products_list_builds_url_and_sends_auth() {
        let ctx = TestContext::new().with_response(json!([{ "id": 1, "name": "Hat" }]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.products.list", br#"{"page":1,"per_page":5}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value[0]["name"], "Hat");
        // Without `search` the request is the plain passthrough query.
        let ctx = plugin.context;
        assert!(ctx.requests.iter().any(|(method, url, _, _)| {
            method == "Get"
                && url.starts_with("https://shop.example.com/")
                && url.contains("/wp-json/wc/v3/products")
                && url.contains("page=1")
                && url.contains("per_page=5")
        }));
    }

    #[test]
    fn products_search_matches_name_and_sku() {
        // WooCommerce's own search only knows names, so `search` scans the
        // shop locally: two products, one matched by name, one by SKU.
        let ctx = TestContext::new().with_response(json!([
            { "id": 1, "name": "Hat", "sku": "HAT-1" },
            { "id": 2, "name": "Belt", "sku": "hat-99" },
            { "id": 3, "name": "Belt", "sku": "BLT-3" },
        ]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.products.list", br#"{"search":"hat"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        let ids: Vec<i64> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, vec![1, 2], "name match and case-insensitive SKU match");
        // The scan goes through the plain endpoint with its own paging.
        let ctx = plugin.context;
        assert!(
            ctx.requests.iter().any(|(_, url, _, _)| {
                url.contains("/wp-json/wc/v3/products?page=1&per_page=100")
            })
        );
        assert!(
            !ctx.requests
                .iter()
                .any(|(_, url, _, _)| url.contains("search=")),
            "the local scan must not pre-filter by the shop's own search"
        );
    }

    #[test]
    fn products_search_with_no_match_returns_empty() {
        let ctx = TestContext::new().with_response(json!([
            { "id": 3, "name": "Belt", "sku": "BLT-3" },
        ]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.products.list", br#"{"search":"hat"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value.as_array().unwrap().len(), 0);
    }

    #[test]
    fn orders_search_matches_number_name_and_phone() {
        let ctx = TestContext::new().with_response(json!([
            {
                "id": 7,
                "number": "1042",
                "billing": { "first_name": "Ali", "last_name": "Rezaei", "phone": "09121234567" }
            },
            {
                "id": 8,
                "number": "1043",
                "billing": { "first_name": "Sara", "last_name": "Karimi", "phone": "09359998877" }
            },
        ]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();

        // By phone number.
        let out = plugin
            .call("store.orders.list", br#"{"search":"0912"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value[0]["id"], 7);

        // By order number.
        let out = plugin
            .call("store.orders.list", br#"{"search":"1043"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value[0]["id"], 8);

        // By customer name (case-insensitive).
        let out = plugin
            .call("store.orders.list", br#"{"search":"sara"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value[0]["id"], 8);
    }

    #[test]
    fn products_create_sends_name_and_fields() {
        let ctx = TestContext::new().with_response(json!({ "id": 42, "name": "Cap" }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call(
                "store.products.create",
                br#"{"name":"Cap","regular_price":"990000","status":"publish"}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["id"], 42);
        let ctx = plugin.context;
        assert!(ctx.requests.iter().any(|(method, url, _, body)| {
            method == "Post"
                && url.ends_with("/wp-json/wc/v3/products")
                && serde_json::from_slice::<Value>(body)
                    .map(|b| b["name"] == "Cap")
                    .unwrap_or(false)
        }));
    }

    #[test]
    fn media_upload_posts_raw_bytes_to_the_media_endpoint() {
        let ctx = TestContext::new().with_response(json!({
            "id": 7,
            "source_url": "https://shop.example.com/wp-content/uploads/photo.jpg",
        }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        // The decoded bytes — not the base64 text — have to reach WordPress.
        let payload: &[u8] = b"\xff\xd8\xff\xe0jpeg-bytes";
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, payload);
        let input = json!({
            "filename": "photo.jpg",
            "mime_type": "image/jpeg",
            "data_base64": encoded,
        });
        let out = plugin
            .call(
                "store.media.upload",
                serde_json::to_string(&input).unwrap().as_bytes(),
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["id"], 7);
        assert_eq!(
            value["url"],
            "https://shop.example.com/wp-content/uploads/photo.jpg"
        );

        let ctx = plugin.context;
        let (_, url, headers, body) = ctx
            .requests
            .iter()
            .find(|(method, _, _, _)| method == "Post")
            .expect("the upload is one POST");
        assert!(
            url.ends_with("/wp-json/wp/v2/media"),
            "wrong endpoint: {url}"
        );
        assert_eq!(body.as_slice(), payload, "the body must be the file bytes");
        assert!(
            headers
                .iter()
                .any(|(name, value)| name.as_str() == "Content-Type" && value == "image/jpeg"),
            "wrong Content-Type: {headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|(name, value)| name.as_str() == "Content-Disposition"
                    && value == "attachment; filename=\"photo.jpg\""),
            "wrong Content-Disposition: {headers:?}"
        );
        // `wp/v2` rejects the consumer key with `invalid_username`, so the
        // upload must authenticate as WordPress, not as WooCommerce.
        let expected = format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                "shopadmin:abcd efgh ijkl mnop".as_bytes()
            )
        );
        let wc_auth = format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                "ck_test_key:cs_test_secret".as_bytes()
            )
        );
        let authorization = headers
            .iter()
            .find(|(name, _)| name.as_str() == "Authorization")
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();
        assert_eq!(
            authorization, expected,
            "the upload must carry the WordPress credentials: {headers:?}"
        );
        assert_ne!(
            authorization, wc_auth,
            "the WooCommerce consumer key must not be sent to wp/v2"
        );
    }

    #[test]
    fn media_upload_requires_wordpress_credentials() {
        // Without the username / Application Password pair the call must
        // fail with guidance instead of sending the consumer key at wp/v2
        // (WordPress would answer `invalid_username`).
        let ctx = TestContext::new()
            .with_response(json!({ "id": 7 }))
            .without_wp_secrets();
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let payload: &[u8] = b"\xff\xd8\xff\xe0jpeg-bytes";
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, payload);
        let err = plugin
            .call(
                "store.media.upload",
                serde_json::to_string(&json!({
                    "filename": "photo.jpg",
                    "mime_type": "image/jpeg",
                    "data_base64": encoded,
                }))
                .unwrap()
                .as_bytes(),
            )
            .unwrap_err();
        match err {
            PluginError::InvalidInput { reason, .. } => {
                assert!(
                    reason.contains("wp_username"),
                    "the error must point at the settings fields: {reason}"
                );
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        // Nothing may reach the network without credentials.
        let ctx = plugin.context;
        assert!(ctx.requests.is_empty(), "no request without credentials");
    }

    #[test]
    fn media_upload_rejects_empty_image_data() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let err = plugin
            .call(
                "store.media.upload",
                br#"{"filename":"photo.jpg","mime_type":"image/jpeg","data_base64":""}"#,
            )
            .unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn orders_create_posts_line_items() {
        let ctx = TestContext::new().with_response(json!({ "id": 9, "status": "pending" }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call(
                "store.orders.create",
                br#"{"line_items":[{"product_id":4,"quantity":2}],"status":"pending"}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["id"], 9);

        let ctx = plugin.context;
        assert!(ctx.requests.iter().any(|(method, url, _, body)| {
            method == "Post"
                && url.ends_with("/wp-json/wc/v3/orders")
                && serde_json::from_slice::<Value>(body)
                    .map(|b| {
                        b["line_items"][0]["product_id"] == 4
                            && b["line_items"][0]["quantity"] == 2
                            && b["status"] == "pending"
                    })
                    .unwrap_or(false)
        }));
    }

    #[test]
    fn orders_create_rejects_an_order_with_no_fields() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        // WooCommerce would store this empty order; nothing could ever pay it.
        let err = plugin.call("store.orders.create", b"{}").unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn products_update_forwards_stock_and_visibility_fields() {
        let ctx = TestContext::new().with_response(json!({ "id": 42, "stock_quantity": 5 }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        plugin
            .call(
                "store.products.update",
                br#"{"id":42,"stock_quantity":5,"manage_stock":true,"catalog_visibility":"hidden"}"#,
            )
            .unwrap();

        let ctx = plugin.context;
        assert!(ctx.requests.iter().any(|(method, url, _, body)| {
            method == "Put"
                && url.ends_with("/wp-json/wc/v3/products/42")
                && serde_json::from_slice::<Value>(body)
                    .map(|b| {
                        b["stock_quantity"] == 5
                            && b["manage_stock"] == true
                            && b["catalog_visibility"] == "hidden"
                    })
                    .unwrap_or(false)
        }));
    }

    #[test]
    fn unknown_tool_is_unsupported() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        let err = plugin.call("store.nope", b"{}").unwrap_err();
        assert!(matches!(err, PluginError::UnsupportedTool { .. }));
    }

    #[test]
    fn unconfigured_shop_tells_caller_to_configure() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());
        let err = plugin.call("store.products.list", b"{}").unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn settings_reports_configuration_without_leaking_secrets() {
        let mut plugin = StoreWooPlugin::new(TestContext::new());

        // Nothing configured yet: the settings page shows empty fields.
        let out = plugin.call("store.settings", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["configured"], json!(false));
        assert_eq!(value["base_url"], json!(""));

        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin.call("store.settings", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["configured"], json!(true));
        assert_eq!(value["base_url"], json!("https://shop.example.com"));
        assert_eq!(value["api"], json!("wc/v3"));
        assert_eq!(
            value["consumer_key_set"],
            json!(true),
            "the page has to know a key exists to draw it as set"
        );
        assert_eq!(
            value["wp_username_set"],
            json!(true),
            "the WordPress username feeds its own field label"
        );
        assert_eq!(
            value["wp_app_password_set"],
            json!(true),
            "the Application Password feeds its own field label"
        );
        assert_eq!(
            value["media_upload_ready"],
            json!(true),
            "both WordPress credentials present means uploads can work"
        );
        assert_eq!(
            value["secrets"]["consumer_key"],
            json!("wc_consumer_key"),
            "the shell writes to the Keystore and must be told the entry name"
        );
        assert_eq!(
            value["secrets"]["wp_username"],
            json!("wp_username"),
            "the shell writes the WordPress username to its own Keystore entry"
        );
        assert_eq!(
            value["secrets"]["wp_app_password"],
            json!("wp_app_password"),
            "the shell writes the Application Password to its own Keystore entry"
        );

        // Presence only: neither secret may appear anywhere in the payload.
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("ck_"), "consumer key leaked: {text}");
        assert!(!text.contains("cs_"), "consumer secret leaked: {text}");
        assert!(
            !text.contains("shopadmin") && !text.contains("abcd efgh"),
            "WordPress credentials leaked: {text}"
        );
    }

    #[test]
    fn settings_reports_missing_wordpress_credentials() {
        // The page draws the fields as unset until the operator fills them
        // in, so a missing Keystore entry has to read back as `false`.
        let ctx = TestContext::new().without_wp_secrets();
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin.call("store.settings", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["wp_username_set"], json!(false));
        assert_eq!(value["wp_app_password_set"], json!(false));
        assert_eq!(value["media_upload_ready"], json!(false));
    }

    #[test]
    fn variations_generate_creates_missing_combinations() {
        // One canned response serves every hop: the product read carries the
        // attributes, the variations read is not an array (so nothing is
        // considered existing), and each POST echoes it back.
        let ctx = TestContext::new().with_response(json!({
            "id": 12,
            "type": "variable",
            "attributes": [
                { "name": "Color", "options": ["Red", "Blue"], "variation": true },
                { "name": "Size", "options": ["S", "M"], "variation": true },
            ],
        }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.variations.generate", br#"{"id":12}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["total_combinations"], 4);
        assert_eq!(value["created"], 4);

        let ctx = plugin.context;
        let posts: Vec<&Vec<u8>> = ctx
            .requests
            .iter()
            .filter(|(method, url, _, _)| {
                method == "Post" && url.contains("/products/12/variations")
            })
            .map(|(_, _, _, body)| body)
            .collect();
        assert_eq!(posts.len(), 4, "one POST per combination");
        let first: Value = serde_json::from_slice(posts[0]).unwrap();
        assert_eq!(first["status"], "publish");
        assert!(!first["attributes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn variations_generate_without_variation_attributes_is_rejected() {
        let ctx = TestContext::new().with_response(json!({
            "id": 12,
            "type": "simple",
            "attributes": [],
        }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let err = plugin
            .call("store.variations.generate", br#"{"id":12}"#)
            .unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn variations_update_sends_fields_to_the_variation_endpoint() {
        let ctx = TestContext::new().with_response(json!({
            "id": 456,
            "regular_price": "990000",
            "stock_quantity": 5,
            "image": { "id": 789 },
        }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call(
                "store.variations.update",
                br#"{"id":12,"variation_id":456,"regular_price":"990000","stock_quantity":5,"image":{"id":789}}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["id"], 456);

        let ctx = plugin.context;
        assert!(ctx.requests.iter().any(|(method, url, _, body)| {
            method == "Put"
                && url.contains("/products/12/variations/456")
                && serde_json::from_slice::<Value>(body)
                    .map(|b| {
                        b["regular_price"] == "990000"
                            && b["stock_quantity"] == 5
                            && b["image"]["id"] == 789
                    })
                    .unwrap_or(false)
        }));
    }

    #[test]
    fn variations_update_without_fields_is_rejected() {
        let ctx = TestContext::new().with_response(json!({ "id": 456 }));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let err = plugin
            .call(
                "store.variations.update",
                br#"{"id":12,"variation_id":456}"#,
            )
            .unwrap_err();
        assert!(matches!(err, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn coupons_get_returns_the_first_match_for_a_code() {
        let ctx = TestContext::new()
            .with_response(json!([{ "id": 3, "code": "SUMMER20", "amount": "20" }]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.coupons.get", br#"{"code":"SUMMER20"}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["code"], "SUMMER20");
        let ctx = plugin.context;
        assert!(
            ctx.requests
                .iter()
                .any(|(_, url, _, _)| url.contains("coupons?code=SUMMER20"))
        );
    }

    #[test]
    fn customers_list_passes_the_query_through() {
        let ctx = TestContext::new().with_response(json!([{ "id": 9, "email": "a@b.c" }]));
        let mut plugin = StoreWooPlugin::new(ctx);
        plugin
            .call(
                "store.configure",
                br#"{"base_url":"https://shop.example.com"}"#,
            )
            .unwrap();
        let out = plugin
            .call("store.customers.list", br#"{"page":2,"per_page":20}"#)
            .unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value[0]["id"], 9);
        let ctx = plugin.context;
        assert!(
            ctx.requests.iter().any(|(_, url, _, _)| {
                url.contains("/wp-json/wc/v3/customers?page=2&per_page=20")
            })
        );
    }
}
