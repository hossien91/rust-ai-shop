import { h, render } from "./vendor/preact.module.js";
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "./vendor/preact-hooks.module.js";
import htm from "./vendor/htm.module.js";

const html = htm.bind(h);
const TOKEN_KEY = "aishop.token";
const MODEL_KEY = "aishop.model";

/* ------------------------------------------------------------------ */
/* Token and HTTP helpers                                              */
/* ------------------------------------------------------------------ */

let cachedToken = null;

function readToken() {
  try {
    if (
      typeof window !== "undefined" &&
      window.android &&
      typeof window.android.token === "function"
    ) {
      const bridged = window.android.token();
      if (bridged) return String(bridged);
    }
  } catch (_) {
    /* the bridge is optional outside Android */
  }
  try {
    const fromQuery = new URLSearchParams(window.location.search).get("token");
    if (fromQuery) {
      window.localStorage.setItem(TOKEN_KEY, fromQuery);
      return fromQuery;
    }
    return window.localStorage.getItem(TOKEN_KEY) || "";
  } catch (_) {
    return "";
  }
}

function getToken() {
  if (cachedToken === null) cachedToken = readToken();
  return cachedToken;
}

async function api(path, options = {}) {
  const headers = { Accept: "application/json" };
  if (options.body !== undefined) headers["Content-Type"] = "application/json";
  const token = getToken();
  if (token) headers.Authorization = "Bearer " + token;
  const response = await fetch(path, {
    method: options.method || "GET",
    headers,
    body:
      options.body !== undefined ? JSON.stringify(options.body) : undefined,
    cache: "no-store",
    signal: options.signal,
  });
  const text = await response.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch (_) {
    data = { raw: text };
  }
  if (!response.ok) {
    const detail = data && data.error;
    const message =
      typeof detail === "string"
        ? detail
        : detail
          ? JSON.stringify(detail)
          : "HTTP " + response.status;
    const error = new Error(message);
    error.status = response.status;
    throw error;
  }
  if (data && typeof data === "object" && data.error) {
    throw new Error(
      typeof data.error === "string" ? data.error : JSON.stringify(data.error),
    );
  }
  return data;
}

async function callTool(tool, input, plugin, approval) {
  const body = { tool, input: input === undefined ? {} : input };
  if (plugin) body.plugin = plugin;
  if (approval) body.approval = approval;
  return api("/call", { method: "POST", body });
}

function hasSecret(name) {
  try {
    return Boolean(
      window.android &&
        typeof window.android.secretHas === "function" &&
        window.android.secretHas(name),
    );
  } catch (_) {
    return false;
  }
}

function saveSecret(name, value) {
  if (
    !window.android ||
    typeof window.android.secretSet !== "function"
  ) {
    throw new Error("ذخیرهٔ کلیدها فقط در اپ اندروید (Keystore) ممکن است.");
  }
  const ok = window.android.secretSet(name, value);
  if (!ok) throw new Error("ذخیرهٔ کلید در Keystore ناموفق بود.");
}

function reloadUi() {
  try {
    if (window.android && typeof window.android.reload === "function") {
      window.android.reload();
      return;
    }
  } catch (_) {
    /* fall through to location.reload */
  }
  window.location.reload();
}

function errorMessage(error) {
  if (!error) return "خطای نامشخص";
  if (typeof error === "string") return error;
  return error.message || String(error);
}

function asArray(value) {
  if (Array.isArray(value)) return value;
  if (value && Array.isArray(value.items)) return value.items;
  if (value && Array.isArray(value.products)) return value.products;
  if (value && Array.isArray(value.orders)) return value.orders;
  return [];
}

function faNumber(value) {
  const number = Number(value);
  if (!Number.isFinite(number)) return "—";
  try {
    return number.toLocaleString("fa-IR");
  } catch (_) {
    return String(number);
  }
}

function productPrice(product) {
  if (!product) return "—";
  if (product.price) return String(product.price);
  if (product.prices && product.prices.price) return String(product.prices.price);
  return "—";
}

function productStock(product) {
  if (!product) return "";
  const quantity = product.stock_quantity;
  if (quantity !== null && quantity !== undefined) {
    return product.stock_status === "instock"
      ? "موجودی: " + faNumber(quantity)
      : "ناموجود";
  }
  return product.stock_status === "instock" ? "موجود" : "ناموجود";
}

function orderCustomer(order) {
  const billing = (order && order.billing) || {};
  const name = [billing.first_name, billing.last_name]
    .filter(Boolean)
    .join(" ")
    .trim();
  return name || billing.email || billing.phone || "مشتری مهمان";
}

/* ------------------------------------------------------------------ */
/* Approval gate                                                       */
/* ------------------------------------------------------------------ */

function useToolRunner() {
  const [pending, setPending] = useState(null);
  const resolverRef = useRef(null);

  const run = useCallback(async (tool, input, plugin) => {
    let response = await callTool(tool, input, plugin);
    if (response && response.requires_approval) {
      const token = response.approval;
      setPending({ tool, input: input || {}, token });
      const confirmed = await new Promise((resolve) => {
        resolverRef.current = resolve;
      });
      setPending(null);
      if (!confirmed) throw new Error("درخواست تأیید رد شد.");
      response = await callTool(tool, input, plugin, token);
    }
    if (
      response &&
      Object.prototype.hasOwnProperty.call(response, "result")
    ) {
      return response.result;
    }
    return response;
  }, []);

  const decide = useCallback((approved) => {
    const resolve = resolverRef.current;
    resolverRef.current = null;
    if (resolve) resolve(approved);
  }, []);

  return { pending, run, decide };
}

function ApprovalModal({ pending, onDecide }) {
  return html`
    <div class="modal-backdrop" role="dialog" aria-modal="true">
      <div class="modal">
        <h2 class="modal-title">تأیید عملیات نوشتن</h2>
        <p class="muted">
          ابزار <strong>${pending.tool}</strong> می‌خواهد تغییری اعمال کند. در صورت
          تأیید، این عملیات یک بار اجرا می‌شود.
        </p>
        <pre class="code" dir="ltr">${JSON.stringify(
          pending.input || {},
          null,
          2,
        )}</pre>
        <div class="row top-gap">
          <button
            type="button"
            class="btn btn-primary grow"
            onClick=${() => onDecide(true)}
          >
            تأیید و اجرا
          </button>
          <button
            type="button"
            class="btn btn-ghost grow"
            onClick=${() => onDecide(false)}
          >
            رد
          </button>
        </div>
      </div>
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* Chat                                                                */
/* ------------------------------------------------------------------ */

function ChatPage({ model, models, onModel }) {
  const [messages, setMessages] = useState(() => [
    {
      role: "assistant",
      content: "سلام! من دستیار فروشگاه هستم. چه کاری برایتان انجام دهم؟",
    },
  ]);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const logRef = useRef(null);
  const abortRef = useRef(null);

  useEffect(() => {
    if (logRef.current) {
      logRef.current.scrollTop = logRef.current.scrollHeight;
    }
  }, [messages, busy]);

  const stop = () => {
    if (abortRef.current) {
      abortRef.current.abort();
      abortRef.current = null;
    }
    setBusy(false);
  };

  const send = async (event) => {
    if (event) event.preventDefault();
    const text = input.trim();
    if (!text || busy) return;
    const next = [...messages, { role: "user", content: text }];
    setMessages(next);
    setInput("");
    setBusy(true);
    setError("");
    const controller = new AbortController();
    abortRef.current = controller;
    try {
      const payload = {
        model,
        messages: next.map(({ role, content }) => ({ role, content })),
      };
      const data = await api("/v1/chat/completions", {
        method: "POST",
        body: payload,
        signal: controller.signal,
      });
      const choice = data && data.choices && data.choices[0];
      const message = (choice && choice.message) || {};
      let content = message.content;
      if (Array.isArray(content)) {
        content = content
          .map((part) =>
            typeof part === "string" ? part : part && part.text ? part.text : "",
          )
          .join("\n");
      }
      if (content === null || content === undefined) content = "";
      const calls = Array.isArray(message.tool_calls) ? message.tool_calls : [];
      const meta =
        data && data.model ? String(data.model) : model;
      setMessages([
        ...next,
        {
          role: "assistant",
          content: String(content) || "(پاسخی برنگشت)",
          calls,
          meta,
        },
      ]);
    } catch (caught) {
      if (caught && (caught.name === "AbortError" || caught.code === 20)) {
        return;
      }
      const message = errorMessage(caught);
      setError(message);
      setMessages([
        ...next,
        {
          role: "assistant",
          content: "خطا در پاسخ مدل: " + message,
          error: true,
        },
      ]);
    } finally {
      if (abortRef.current === controller) {
        abortRef.current = null;
        setBusy(false);
      }
    }
  };

  const modelOptions = useMemo(() => {
    const list = Array.isArray(models) ? [...models] : [];
    if (model && !list.includes(model)) list.unshift(model);
    if (list.length === 0) list.push("big-pickle");
    return list;
  }, [models, model]);

  return html`
    <section class="card chat-card">
      <div class="chat-log" ref=${logRef}>
        ${messages.map(
          (message, index) => html`
            <div
              key=${index}
              class=${"bubble " +
              (message.role === "user" ? "user" : "assistant") +
              (message.error ? " error" : "")}
            >
              ${message.content}
              ${message.calls && message.calls.length > 0
                ? html`<span class="bubble-meta"
                    >درخواست ابزار:
                    ${message.calls
                      .map((call) =>
                        call && call.function
                          ? call.function.name
                          : call && call.name
                            ? call.name
                            : "ابزار",
                      )
                      .join("، ")}</span
                  >`
                : null}
              ${message.meta
                ? html`<span class="bubble-meta">${message.meta}</span>`
                : null}
            </div>
          `,
        )}
        ${busy
          ? html`<div class="bubble assistant"><span class="typing"
              >در حال فکر کردن…</span
            ></div>`
          : null}
      </div>
      ${error
        ? html`<div class="error-box chat-error">${error}</div>`
        : null}
      <form class="composer" onSubmit=${send}>
        <div class="composer-row">
          <select
            class="select"
            value=${model}
            onChange=${(event) => onModel(event.currentTarget.value)}
            aria-label="مدل"
          >
            ${modelOptions.map(
              (name) => html`<option key=${name} value=${name}>${name}</option>`,
            )}
          </select>
          <button
            type="button"
            class="btn btn-ghost btn-small"
            onClick=${() =>
              setMessages([
                {
                  role: "assistant",
                  content: "سلام! من دستیار فروشگاه هستم. چه کاری برایتان انجام دهم؟",
                },
              ])}
          >
            گفتگوی جدید
          </button>
        </div>
        <textarea
          class="textarea"
          rows="2"
          placeholder="پیام خود را بنویسید…"
          value=${input}
          onInput=${(event) => setInput(event.currentTarget.value)}
          onKeyDown=${(event) => {
            if (event.key === "Enter" && !event.shiftKey) {
              event.preventDefault();
              send();
            }
          }}
        ></textarea>
        <div class="composer-row">
          <button
            type="submit"
            class="btn btn-primary grow"
            disabled=${busy || !input.trim()}
          >
            ${busy ? "در حال ارسال…" : "ارسال"}
          </button>
          ${busy
            ? html`<button type="button" class="btn btn-ghost" onClick=${stop}>
                توقف
              </button>`
            : null}
        </div>
      </form>
    </section>
  `;
}

/* ------------------------------------------------------------------ */
/* Store panel                                                         */
/* ------------------------------------------------------------------ */

const SECRET_FIELDS = [
  ["consumer_key", "Consumer Key", "کلید مصرف‌کنندهٔ ووکامرس"],
  ["consumer_secret", "Consumer Secret", "رمز مصرف‌کنندهٔ ووکامرس"],
  ["wp_username", "نام کاربری وردپرس", "برای بارگذاری تصاویر"],
  ["wp_app_password", "Application Password", "برای بارگذاری تصاویر"],
];

function StorePage({ run, onStatus }) {
  const [settings, setSettings] = useState(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [products, setProducts] = useState([]);
  const [orders, setOrders] = useState([]);
  const [dataError, setDataError] = useState("");
  const [tab, setTab] = useState("products");
  const [search, setSearch] = useState("");
  const [saving, setSaving] = useState(false);
  const [baseUrl, setBaseUrl] = useState("");
  const [secretInputs, setSecretInputs] = useState({});
  const [presence, setPresence] = useState({});
  const [showSetup, setShowSetup] = useState(true);

  const loadData = useCallback(
    async (current) => {
      if (!current || !current.configured) {
        setProducts([]);
        setOrders([]);
        setDataError("");
        return;
      }
      const [productResult, orderResult] = await Promise.allSettled([
        run("store.products.list", { per_page: 20 }),
        run("store.orders.list", { per_page: 20 }),
      ]);
      const errors = [];
      if (productResult.status === "fulfilled") {
        setProducts(asArray(productResult.value));
      } else {
        setProducts([]);
        errors.push("محصولات: " + errorMessage(productResult.reason));
      }
      if (orderResult.status === "fulfilled") {
        setOrders(asArray(orderResult.value));
      } else {
        setOrders([]);
        errors.push("سفارش‌ها: " + errorMessage(orderResult.reason));
      }
      setDataError(errors.join(" | "));
    },
    [run],
  );

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const current = await run("store.settings", {});
      setSettings(current);
      setBaseUrl((current && current.base_url) || "");
      setShowSetup(!(current && current.configured));
      const names = (current && current.secrets) || {};
      const nextPresence = {};
      for (const [key, name] of Object.entries(names)) {
        nextPresence[key] = hasSecret(name);
      }
      setPresence(nextPresence);
      await loadData(current);
      if (onStatus) onStatus();
    } catch (caught) {
      setSettings(null);
      setError(errorMessage(caught));
    } finally {
      setLoading(false);
    }
  }, [run, loadData, onStatus]);

  useEffect(() => {
    load();
  }, [load]);

  const save = async (event) => {
    if (event) event.preventDefault();
    setSaving(true);
    setNotice("");
    setError("");
    try {
      const url = baseUrl.trim();
      if (!url) throw new Error("آدرس فروشگاه را وارد کنید.");
      if (!url.startsWith("https://")) {
        throw new Error("آدرس فروشگاه باید با https:// شروع شود.");
      }
      const names = (settings && settings.secrets) || {
        consumer_key: "wc_consumer_key",
        consumer_secret: "wc_consumer_secret",
        wp_username: "wp_username",
        wp_app_password: "wp_app_password",
      };
      let saved = 0;
      for (const [key] of SECRET_FIELDS) {
        const value = (secretInputs[key] || "").trim();
        if (!value) continue;
        saveSecret(names[key] || key, value);
        saved += 1;
      }
      await run("store.configure", { base_url: url.replace(/\/+$/, "") });
      setSecretInputs({});
      setNotice(
        saved > 0
          ? "تنظیمات و کلیدها ذخیره شد."
          : "تنظیمات فروشگاه ذخیره شد.",
      );
      await load();
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setSaving(false);
    }
  };

  const filteredProducts = useMemo(() => {
    const term = search.trim().toLowerCase();
    if (!term) return products;
    return products.filter((product) => {
      const name = String((product && product.name) || "").toLowerCase();
      const sku = String((product && product.sku) || "").toLowerCase();
      const id = String((product && product.id) || "").toLowerCase();
      return name.includes(term) || sku.includes(term) || id.includes(term);
    });
  }, [products, search]);

  const filteredOrders = useMemo(() => {
    const term = search.trim().toLowerCase();
    if (!term) return orders;
    return orders.filter((order) => {
      const number = String((order && order.number) || "").toLowerCase();
      const id = String((order && order.id) || "").toLowerCase();
      const customer = orderCustomer(order).toLowerCase();
      const status = String((order && order.status) || "").toLowerCase();
      return (
        number.includes(term) ||
        id.includes(term) ||
        customer.includes(term) ||
        status.includes(term)
      );
    });
  }, [orders, search]);

  const revenue = useMemo(() => {
    let total = 0;
    let currency = "";
    for (const order of orders) {
      const amount = Number(order && order.total);
      if (Number.isFinite(amount)) total += amount;
      if (!currency && order && order.currency) currency = String(order.currency);
    }
    return { total, currency };
  }, [orders]);

  if (loading && !settings) {
    return html`<section class="card">
      <p class="muted">در حال بارگذاری اطلاعات فروشگاه…</p>
    </section>`;
  }

  if (!settings) {
    return html`
      <section class="card stack">
        <h2>فروشگاه</h2>
        <div class="error-box">
          ${error || "پلاگین فروشگاه (store-woo) در دسترس نیست."}
        </div>
        <button class="btn btn-primary" type="button" onClick=${load}>
          تلاش مجدد
        </button>
      </section>
    `;
  }

  return html`
    <div class="stack">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}
      ${dataError ? html`<div class="warn-box">${dataError}</div>` : null}

      <div class="stat-grid">
        <div class="stat">
          <b>${faNumber(products.length)}</b>
          <span>محصول</span>
        </div>
        <div class="stat">
          <b>${faNumber(orders.length)}</b>
          <span>سفارش</span>
        </div>
        <div class="stat">
          <b>${faNumber(revenue.total)}</b>
          <span>${revenue.currency || "مجموع فروش"}</span>
        </div>
      </div>

      <section class="card stack">
        <div class="row-between">
          <h2>اتصال به ووکامرس</h2>
          <button
            type="button"
            class="btn btn-ghost btn-small"
            onClick=${() => setShowSetup(!showSetup)}
          >
            ${showSetup ? "بستن" : "ویرایش"}
          </button>
        </div>
        <p class="muted small">
          ${settings.configured
            ? "فروشگاه متصل است: " + (settings.base_url || "")
            : "برای شروع، آدرس فروشگاه و کلیدهای ووکامرس را وارد کنید."}
          کلیدها فقط در Keystore اندروید ذخیره می‌شوند و از رابط محلی عبور
          نمی‌کنند.
        </p>
        ${showSetup
          ? html`<form onSubmit=${save}>
                <div class="field">
                  <label for="store-url">آدرس فروشگاه (https)</label>
                  <input
                    id="store-url"
                    class="input"
                    dir="ltr"
                    type="url"
                    required
                    placeholder="https://shop.example.com"
                    value=${baseUrl}
                    onInput=${(event) =>
                      setBaseUrl(event.currentTarget.value)}
                  />
                </div>
                ${SECRET_FIELDS.map(([key, label, hint]) => {
                  const names = settings.secrets || {};
                  const stored = presence[key] || hasSecret(names[key] || key);
                  return html`<div class="field" key=${key}>
                    <label for=${"secret-" + key}>
                      ${label} ${stored
                        ? html`<span class="badge ok">تنظیم‌شده</span>`
                        : null}
                    </label>
                    <input
                      id=${"secret-" + key}
                      class="input"
                      dir="ltr"
                      type="password"
                      autocomplete="off"
                      placeholder=${stored
                        ? "ذخیره‌شده در Keystore؛ برای تغییر مقدار جدید وارد کنید"
                        : hint}
                      value=${secretInputs[key] || ""}
                      onInput=${(event) => {
                        const value = event.currentTarget.value;
                        setSecretInputs((previous) => ({
                          ...previous,
                          [key]: value,
                        }));
                      }}
                    />
                  </div>`;
                })}
                <button
                  type="submit"
                  class="btn btn-primary btn-block"
                  disabled=${saving}
                >
                  ${saving ? "در حال ذخیره…" : "ذخیرهٔ تنظیمات"}
                </button>
              </form>`
          : null}
      </section>

      ${settings.configured
        ? html`<section class="card stack">
            <div class="row-between">
              <h2>داده‌های فروشگاه</h2>
              <button
                type="button"
                class="btn btn-ghost btn-small"
                disabled=${loading}
                onClick=${load}
              >
                ${loading ? "به‌روزرسانی…" : "به‌روزرسانی"}
              </button>
            </div>
            ${loading
              ? html`<p class="muted">در حال بارگذاری محصولات و سفارش‌ها…</p>`
              : null}
            <div class="tabs">
              <button
                type="button"
                class=${"tab" + (tab === "products" ? " active" : "")}
                onClick=${() => setTab("products")}
              >
                محصولات (${faNumber(products.length)})
              </button>
              <button
                type="button"
                class=${"tab" + (tab === "orders" ? " active" : "")}
                onClick=${() => setTab("orders")}
              >
                سفارش‌ها (${faNumber(orders.length)})
              </button>
            </div>
            <input
              class="input"
              type="search"
              placeholder="جستجو در نام، شناسه، مشتری یا وضعیت…"
              value=${search}
              onInput=${(event) => setSearch(event.currentTarget.value)}
            />
            ${tab === "products"
              ? html`<div>
                  ${filteredProducts.length === 0
                    ? html`<div class="empty">محصولی پیدا نشد.</div>`
                    : filteredProducts.map(
                        (product) => html`
                          <div class="list-item" key=${String(product.id)}>
                            ${product.images &&
                            product.images[0] &&
                            product.images[0].src
                              ? html`<img
                                  class="item-thumb"
                                  src=${product.images[0].src}
                                  alt=${String(product.name || "محصول")}
                                  loading="lazy"
                                />`
                              : html`<div class="item-thumb"></div>`}
                            <div class="grow">
                              <div class="item-title">
                                ${product.name || "محصول بدون نام"}
                              </div>
                              <div class="item-sub">
                                شناسه: ${faNumber(product.id)}
                                ${product.sku ? " • SKU: " + product.sku : ""}
                                ${" • " + productStock(product)}
                              </div>
                              <div class="item-sub">
                                قیمت: ${productPrice(product)}
                              </div>
                            </div>
                          </div>
                        `,
                      )}
                </div>`
              : html`<div>
                  ${filteredOrders.length === 0
                    ? html`<div class="empty">سفارشی پیدا نشد.</div>`
                    : filteredOrders.map(
                        (order) => html`
                          <div class="list-item" key=${String(order.id)}>
                            <div class="grow">
                              <div class="item-title">
                                سفارش #${order.number || faNumber(order.id)}
                                <span
                                  class=${"badge " +
                                  (order.status === "completed"
                                    ? "ok"
                                    : order.status === "cancelled" ||
                                        order.status === "failed"
                                      ? "failed"
                                      : "")}
                                >
                                  ${order.status || "—"}
                                </span>
                              </div>
                              <div class="item-sub">
                                ${orderCustomer(order)}
                              </div>
                              <div class="item-sub">
                                مبلغ: ${faNumber(order.total)}
                                ${order.currency || ""}
                              </div>
                            </div>
                          </div>
                        `,
                      )}
                </div>`}
          </section>`
        : null}
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* Plugins                                                             */
/* ------------------------------------------------------------------ */

function PluginsPage() {
  const [plugins, setPlugins] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [catalog, setCatalog] = useState(null);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogError, setCatalogError] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const data = await api("/plugins");
      const body = (data && data.result) || {};
      setPlugins(Array.isArray(body) ? body : body.plugins || []);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const toggle = async (plugin) => {
    setBusy(plugin.id);
    setNotice("");
    try {
      const action = plugin.enabled ? "disable" : "enable";
      await api("/plugins/" + encodeURIComponent(plugin.id) + "/" + action, {
        method: "POST",
        body: {},
      });
      setNotice(
        (plugin.enabled ? "غیرفعال شد: " : "فعال شد: ") + plugin.id,
      );
      await load();
    } catch (caught) {
      setNotice("عملیات ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const remove = async (plugin) => {
    if (
      typeof window.confirm === "function" &&
      !window.confirm("پلاگین " + plugin.id + " حذف شود؟")
    ) {
      return;
    }
    setBusy(plugin.id);
    setNotice("");
    try {
      await api("/plugins/" + encodeURIComponent(plugin.id), {
        method: "DELETE",
      });
      setNotice("حذف شد: " + plugin.id);
      await load();
    } catch (caught) {
      setNotice("حذف ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const reload = async () => {
    setBusy("__reload__");
    setNotice("");
    try {
      await api("/plugins/reload", { method: "POST", body: {} });
      setNotice("پلاگین‌ها بازخوانی شدند.");
      await load();
    } catch (caught) {
      setNotice("بازخوانی ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const loadCatalog = async () => {
    setCatalogLoading(true);
    setCatalogError("");
    try {
      const data = await api("/catalog");
      setCatalog((data && data.result) || { packages: [] });
    } catch (caught) {
      setCatalogError(errorMessage(caught));
      setCatalog(null);
    } finally {
      setCatalogLoading(false);
    }
  };

  const install = async (pkg) => {
    if (!pkg.url || !pkg.sha256) {
      setNotice("بستهٔ " + pkg.id + " آدرس یا checksum ندارد.");
      return;
    }
    setBusy("install:" + pkg.id);
    setNotice("");
    try {
      await api("/plugins/install", {
        method: "POST",
        body: { url: pkg.url, sha256: pkg.sha256, overwrite: true },
      });
      setNotice("نصب شد: " + pkg.id + " " + (pkg.version || ""));
      await load();
    } catch (caught) {
      setNotice("نصب ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const installed = useMemo(() => {
    const set = new Set();
    for (const plugin of plugins) set.add(plugin.id);
    return set;
  }, [plugins]);

  const catalogPlugins = useMemo(() => {
    const packages =
      catalog && Array.isArray(catalog.packages) ? catalog.packages : [];
    return packages.filter((pkg) => pkg && pkg.kind === "plugin");
  }, [catalog]);

  return html`
    <div class="stack">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}

      <section class="card stack">
        <div class="row-between">
          <h2>پلاگین‌های نصب‌شده (${faNumber(plugins.length)})</h2>
          <div class="row">
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${!!busy}
              onClick=${reload}
            >
              بازخوانی
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${loading}
              onClick=${load}
            >
              به‌روزرسانی
            </button>
          </div>
        </div>
        ${loading && plugins.length === 0
          ? html`<p class="muted">در حال بارگذاری…</p>`
          : plugins.length === 0
            ? html`<div class="empty">هیچ پلاگینی نصب نیست.</div>`
            : plugins.map(
                (plugin) => html`
                  <div class="plugin-card" key=${plugin.id}>
                    <div class="row-between">
                      <strong>${plugin.id}</strong>
                      <span
                        class=${"badge " +
                        (plugin.status || (plugin.enabled ? "loaded" : "disabled"))}
                      >
                        ${plugin.status || (plugin.enabled ? "loaded" : "disabled")}
                        ${plugin.version ? " • v" + plugin.version : ""}
                      </span>
                    </div>
                    ${plugin.roles && plugin.roles.length > 0
                      ? html`<div class="row">
                          ${plugin.roles.map(
                            (role) => html`<span class="chip" key=${role}>${role}</span>`,
                          )}
                        </div>`
                      : null}
                    ${plugin.tools && plugin.tools.length > 0
                      ? html`<div class="plugin-tools">
                          ابزارها (${faNumber(plugin.tools.length)}):
                          ${plugin.tools.join("، ")}
                        </div>`
                      : null}
                    ${plugin.error
                      ? html`<div class="error-box">${plugin.error}</div>`
                      : null}
                    <div class="plugin-actions">
                      <button
                        type="button"
                        class="btn btn-small"
                        disabled=${!!busy}
                        onClick=${() => toggle(plugin)}
                      >
                        ${plugin.enabled ? "غیرفعال کردن" : "فعال کردن"}
                      </button>
                      <button
                        type="button"
                        class="btn btn-small btn-danger"
                        disabled=${!!busy}
                        onClick=${() => remove(plugin)}
                      >
                        حذف
                      </button>
                    </div>
                  </div>
                `,
              )}
      </section>

      <section class="card stack">
        <div class="row-between">
          <h2>کاتالوگ بسته‌ها</h2>
          <button
            type="button"
            class="btn btn-ghost btn-small"
            disabled=${catalogLoading}
            onClick=${loadCatalog}
          >
            ${catalogLoading ? "در حال دریافت…" : "دریافت کاتالوگ"}
          </button>
        </div>
        ${catalogError
          ? html`<div class="error-box">${catalogError}</div>`
          : null}
        ${catalog && catalogPlugins.length === 0
          ? html`<div class="empty">بسته‌ای در کاتالوگ نیست.</div>`
          : null}
        ${catalogPlugins.map(
          (pkg) => html`
            <div class="list-item" key=${"catalog-" + pkg.id}>
              <div class="grow">
                <div class="item-title">
                  ${pkg.name || pkg.id}
                  <span class="badge">${pkg.version || "—"}</span>
                  ${installed.has(pkg.id)
                    ? html`<span class="badge ok">نصب‌شده</span>`
                    : null}
                </div>
                <div class="item-sub">
                  ${pkg.id}
                  ${pkg.roles && pkg.roles.length > 0
                    ? " • نقش‌ها: " + pkg.roles.join("، ")
                    : ""}
                </div>
              </div>
              <button
                type="button"
                class="btn btn-primary btn-small"
                disabled=${!!busy}
                onClick=${() => install(pkg)}
              >
                ${busy === "install:" + pkg.id
                  ? "در حال نصب…"
                  : installed.has(pkg.id)
                    ? "به‌روزرسانی"
                    : "نصب"}
              </button>
            </div>
          `,
        )}
      </section>
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* Settings                                                            */
/* ------------------------------------------------------------------ */

const ACCESS_MODES = [
  ["ask", "بپرس", "نوشتن فقط با تأیید دو مرحله‌ای اجرا می‌شود."],
  ["full", "کامل", "نوشتن بدون تأیید اجرا می‌شود."],
  ["readonly", "فقط‌خواندنی", "هر عملیات نوشتن رد می‌شود."],
];

function SettingsPage({ model, models, onModel }) {
  const [access, setAccess] = useState("ask");
  const [providers, setProviders] = useState({ selection: {}, roles: {} });
  const [status, setStatus] = useState(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");

  const load = useCallback(async () => {
    setError("");
    const [accessResult, providersResult, statusResult] =
      await Promise.allSettled([
        api("/access"),
        api("/providers"),
        api("/ui/status"),
      ]);
    if (accessResult.status === "fulfilled") {
      setAccess((accessResult.value.result && accessResult.value.result.mode) || "ask");
    } else {
      setError("خواندن حالت دسترسی: " + errorMessage(accessResult.reason));
    }
    if (providersResult.status === "fulfilled") {
      setProviders(
        (providersResult.value && providersResult.value.result) || {
          selection: {},
          roles: {},
        },
      );
    }
    if (statusResult.status === "fulfilled") {
      setStatus((statusResult.value && statusResult.value.result) || null);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const changeAccess = async (mode) => {
    setBusy("access");
    setNotice("");
    setError("");
    try {
      const data = await api("/access", { method: "PUT", body: { mode } });
      setAccess((data.result && data.result.mode) || mode);
      setNotice("حالت دسترسی ذخیره شد.");
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const chooseProvider = async (role, pluginId) => {
    setBusy("provider:" + role);
    setNotice("");
    setError("");
    try {
      const data = await api("/providers", {
        method: "PUT",
        body: { role, plugin: pluginId },
      });
      setProviders(data.result || providers);
      setNotice("ارائه‌دهندهٔ " + role + " تغییر کرد.");
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const reloadUiNow = async () => {
    setBusy("ui");
    setNotice("");
    setError("");
    try {
      await api("/ui/reload", { method: "POST", body: {} });
      setNotice("در حال بازخوانی رابط کاربری…");
      setTimeout(reloadUi, 150);
    } catch (caught) {
      setError(errorMessage(caught));
      setBusy("");
    }
  };

  const roleEntries = Object.entries(
    (providers && providers.roles) || {},
  ).sort(([left], [right]) => left.localeCompare(right));
  const selection = (providers && providers.selection) || {};
  const modelList = Array.isArray(models) ? models : [];

  return html`
    <div class="stack">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}

      <section class="card stack">
        <h2>حالت دسترسی</h2>
        <p class="muted small">
          تعیین می‌کند ابزارهای نوشتن (از جمله ui.apply و ui.rollback) چگونه
          اجرا شوند.
        </p>
        ${ACCESS_MODES.map(([mode, label, hint]) => html`
          <label class="list-item" key=${mode}>
            <input
              type="radio"
              name="access-mode"
              checked=${access === mode}
              disabled=${busy === "access"}
              onChange=${() => changeAccess(mode)}
            />
            <div class="grow">
              <div class="item-title">${label}</div>
              <div class="item-sub">${hint}</div>
            </div>
          </label>
        `)}
      </section>

      <section class="card stack">
        <h2>ارائه‌دهنده‌ها</h2>
        ${roleEntries.length === 0
          ? html`<div class="empty">نقشی برای انتخاب وجود ندارد.</div>`
          : roleEntries.map(([role, candidates]) => html`
              <div class="list-item" key=${role}>
                <div class="grow">
                  <div class="item-title">${role}</div>
                  <div class="item-sub">
                    انتخاب فعلی: ${selection[role] || "—"}
                  </div>
                  <div class="row top-gap-sm">
                    ${(candidates || []).map(
                      (candidate) => html`
                        <button
                          type="button"
                          key=${candidate}
                          class=${"btn btn-small " +
                          (selection[role] === candidate
                            ? "btn-primary"
                            : "btn-ghost")}
                          disabled=${busy === "provider:" + role}
                          onClick=${() => chooseProvider(role, candidate)}
                        >
                          ${candidate}
                        </button>
                      `,
                    )}
                  </div>
                </div>
              </div>
            `)}
      </section>

      <section class="card stack">
        <h2>مدل پیش‌فرض</h2>
        <div class="field">
          <label for="default-model">مدل گفتگو</label>
          <select
            id="default-model"
            class="select"
            value=${model}
            onChange=${(event) => onModel(event.currentTarget.value)}
          >
            ${(modelList.includes(model) || !model
              ? modelList
              : [model, ...modelList]
            ).map((name) => html`<option key=${name} value=${name}>${name}</option>`)}
          </select>
          <span class="hint">
            فهرست از <code dir="ltr">GET /v1/models</code> خوانده می‌شود.
          </span>
        </div>
      </section>

      <section class="card stack">
        <div class="row-between">
          <h2>رابط کاربری قابل ویرایش</h2>
          <button
            type="button"
            class="btn btn-ghost btn-small"
            onClick=${load}
          >
            به‌روزرسانی وضعیت
          </button>
        </div>
        ${status
          ? html`<div class="row">
              <span class="badge ${status.state === "ready" ? "ok" : "failed"}">
                ${status.state === "ready" ? "آماده" : "ناقص"}
              </span>
              <span class="chip">نسخه: ${status.version}</span>
              <span class="chip">
                نسخهٔ قبلی: ${status.previous_version ?? "—"}
              </span>
              <span class="chip">شمارندهٔ بارگذاری: ${status.reload}</span>
              <span class="chip">
                فایل‌ها: ${(status.files || []).length}
              </span>
              ${status.candidate_ready
                ? html`<span class="badge ok">کاندیدای آمادهٔ اعمال</span>`
                : status.has_candidate
                  ? html`<span class="badge disabled">کاندیدای ناقص</span>`
                  : null}
            </div>`
          : html`<p class="muted">وضعیت رابط در دسترس نیست.</p>`}
        <p class="muted small">
          تغییرات ایجنت ابتدا در <code dir="ltr">candidate</code> نوشته
          می‌شوند؛ پس از <code dir="ltr">ui.apply</code> و افزایش نسخه،
          WebView به‌صورت خودکار بارگذاری می‌شود.
        </p>
        <button
          type="button"
          class="btn btn-primary"
          disabled=${busy === "ui"}
          onClick=${reloadUiNow}
        >
          ${busy === "ui" ? "در حال بازخوانی…" : "بارگذاری مجدد رابط"}
        </button>
      </section>

      <section class="card stack">
        <h2>درباره</h2>
        <p class="muted small">
          دستیار فروشگاه — رابط کاربری بدون بیلد (Preact + htm) که از
          <code dir="ltr">filesDir/ui</code> سرو می‌شود و از طریق سرور محلی
          <code dir="ltr">127.0.0.1:8080</code> با موتور و پلاگین‌ها صحبت می‌کند.
          برای ویرایش توسط ایجنت از ابزارهای <code dir="ltr">ui.*</code>
          استفاده کنید.
        </p>
      </section>
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* App shell                                                           */
/* ------------------------------------------------------------------ */

const TABS = [
  ["chat", "💬", "چت"],
  ["store", "🛍️", "فروشگاه"],
  ["plugins", "🧩", "افزونه‌ها"],
  ["settings", "⚙️", "تنظیمات"],
];

function App() {
  const [page, setPage] = useState("chat");
  const [health, setHealth] = useState({ state: "loading", text: "در حال بررسی…" });
  const [models, setModels] = useState([]);
  const [model, setModel] = useState(() => {
    try {
      return window.localStorage.getItem(MODEL_KEY) || "big-pickle";
    } catch (_) {
      return "big-pickle";
    }
  });
  const runner = useToolRunner();
  const initialReloadRef = useRef(null);

  const refreshHealth = useCallback(async () => {
    try {
      const data = await api("/health");
      const bad = data && data.ok === false;
      const name =
        data && data.store_name
          ? "فروشگاه: " + data.store_name
          : bad
            ? "ناسالم"
            : "سالم";
      setHealth({ state: bad ? "bad" : "ok", text: name });
    } catch (_) {
      setHealth({ state: "bad", text: "قطع" });
    }
  }, []);

  const refreshModels = useCallback(async () => {
    try {
      const data = await api("/v1/models");
      const list = ((data && data.data) || [])
        .map((item) => item && item.id)
        .filter(Boolean);
      setModels(list);
    } catch (_) {
      setModels([]);
    }
  }, []);

  const refreshStatus = useCallback(async () => {
    try {
      const data = await api("/ui/status");
      return (data && data.result) || null;
    } catch (_) {
      return null;
    }
  }, []);

  const selectModel = useCallback((name) => {
    setModel(name);
    try {
      window.localStorage.setItem(MODEL_KEY, name);
    } catch (_) {
      /* storage may be unavailable */
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      const status = await refreshStatus();
      if (cancelled) return;
      if (status) initialReloadRef.current = status.reload ?? null;
      // Tell the native shell the UI rendered successfully. If this does not
      // arrive within its five-second watchdog, the shell restores `previous`.
      const version =
        status && status.version !== undefined && status.version !== null
          ? String(status.version)
          : "1";
      if (
        window.android &&
        typeof window.android.uiReady === "function"
      ) {
        try {
          window.android.uiReady(version);
        } catch (_) {
          /* bridge failure must not take the UI down */
        }
      }
      refreshHealth();
      refreshModels();
    })();
    return () => {
      cancelled = true;
    };
  }, [refreshHealth, refreshModels, refreshStatus]);

  useEffect(() => {
    const timer = setInterval(refreshHealth, 15000);
    return () => clearInterval(timer);
  }, [refreshHealth]);

  useEffect(() => {
    // Poll the store's reload counter so an apply/rollback from the agent
    // (or POST /ui/reload) refreshes the WebView without a native callback.
    const timer = setInterval(async () => {
      const status = await refreshStatus();
      if (!status) return;
      if (initialReloadRef.current === null) {
        initialReloadRef.current = status.reload ?? null;
        return;
      }
      if ((status.reload ?? null) !== initialReloadRef.current) {
        initialReloadRef.current = status.reload;
        reloadUi();
      }
    }, 2500);
    return () => clearInterval(timer);
  }, [refreshStatus]);

  return html`
    <div class="app">
      <header class="app-header">
        <div class="brand">
          <span class="brand-mark" aria-hidden="true">ف</span>
          <span class="brand-text">
            <strong>دستیار فروشگاه</strong>
            <small>${health.text}</small>
          </span>
        </div>
        <span class=${"health-pill " + health.state} aria-label="وضعیت موتور">
          ${health.state === "ok"
            ? "متصل"
            : health.state === "loading"
              ? "بررسی"
              : "خطا"}
        </span>
      </header>

      <main class="main">
        ${page === "chat"
          ? html`<${ChatPage}
              model=${model}
              models=${models}
              onModel=${selectModel}
            />`
          : null}
        ${page === "store"
          ? html`<${StorePage} run=${runner.run} onStatus=${refreshHealth} />`
          : null}
        ${page === "plugins" ? html`<${PluginsPage} />` : null}
        ${page === "settings"
          ? html`<${SettingsPage}
              model=${model}
              models=${models}
              onModel=${selectModel}
            />`
          : null}
      </main>

      <nav class="bottom-nav" aria-label="ناوبری اصلی">
        ${TABS.map(([id, icon, label]) => html`
          <button
            key=${id}
            type="button"
            class=${"nav-btn" + (page === id ? " active" : "")}
            aria-current=${page === id ? "page" : "false"}
            onClick=${() => setPage(id)}
          >
            <span class="nav-icon" aria-hidden="true">${icon}</span>
            <span>${label}</span>
          </button>
        `)}
      </nav>

      ${runner.pending
        ? html`<${ApprovalModal}
            pending=${runner.pending}
            onDecide=${runner.decide}
          />`
        : null}
    </div>
  `;
}

render(html`<${App} />`, document.getElementById("app"));
