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

function ConfirmDialog({ message, onDecide }) {
  return html`
    <div class="modal-backdrop" role="dialog" aria-modal="true">
      <div class="modal">
        <h2 class="modal-title">تأیید عملیات</h2>
        <p class="muted">${message}</p>
        <div class="row top-gap">
          <button
            type="button"
            class="btn btn-primary grow"
            onClick=${() => onDecide(true)}
          >
            تأیید
          </button>
          <button
            type="button"
            class="btn btn-ghost grow"
            onClick=${() => onDecide(false)}
          >
            لغو
          </button>
        </div>
      </div>
    </div>
  `;
}

function useConfirm() {
  const [pending, setPending] = useState(null);
  const resolverRef = useRef(null);
  const confirm = useCallback(
    (message) =>
      new Promise((resolve) => {
        resolverRef.current = resolve;
        setPending(message);
      }),
    [],
  );
  const decide = useCallback((approved) => {
    const resolve = resolverRef.current;
    resolverRef.current = null;
    setPending(null);
    if (resolve) resolve(approved);
  }, []);
  return { pending, confirm, decide };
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

const BUILTIN_CONFIG_KINDS = ["text", "number", "boolean", "secret"];

// The host forwards the schema verbatim, so the UI is the side that decides
// which widgets exist. Unknown kinds fall back to a plain text input, which
// keeps a plugin written for a newer UI usable on an older one.
function fieldKind(field) {
  return BUILTIN_CONFIG_KINDS.includes(field && field.kind)
    ? field.kind
    : "text";
}

function fieldBoolean(value) {
  if (typeof value === "boolean") return value;
  if (typeof value === "number") return value !== 0;
  if (typeof value === "string") {
    const normalized = value.trim().toLowerCase();
    return (
      normalized === "true" ||
      normalized === "1" ||
      normalized === "yes" ||
      normalized === "on"
    );
  }
  return Boolean(value);
}

function fieldDefaultValue(field) {
  if (fieldKind(field) === "boolean") return fieldBoolean(field.default);
  if (field.default === undefined || field.default === null) return "";
  if (typeof field.default === "object") return "";
  return String(field.default);
}

function pluginConfigFields(plugin) {
  const config = plugin && plugin.config;
  if (!config || !Array.isArray(config.fields)) return [];
  const seen = new Set();
  const fields = [];
  for (const raw of config.fields) {
    if (!raw || typeof raw !== "object") continue;
    const key = typeof raw.key === "string" ? raw.key.trim() : "";
    if (!key || seen.has(key)) continue;
    seen.add(key);
    const label =
      typeof raw.label === "string" && raw.label.trim() ? raw.label : key;
    const kind =
      typeof raw.kind === "string" && raw.kind.trim()
        ? raw.kind.trim()
        : "text";
    fields.push({ ...raw, key, label, kind });
  }
  return fields;
}

/*
 * The detail page of one installed plugin. Its settings form is rendered
 * from the `[[config]]` block the plugin declares in `plugin.toml` (served
 * in `GET /plugins`), so a plugin author writes fields, not UI code.
 *
 * Non-secret fields are sent together to the plugin's `config.tool` and
 * current values are pre-filled from `config.read_tool` when it has one.
 * Secret fields are never sent over the local bridge: each one is written
 * straight to the Android Keystore under its `key`, which is the secret
 * name the plugin reads back through its `secrets` capability.
 */
function PluginDetail({ plugin, confirm, onBack, onToggle, onRemove }) {
  const fields = pluginConfigFields(plugin);
  const config = (plugin && plugin.config) || {};
  const readTool = config.read_tool || "";
  const saveTool = config.tool || "";
  const [values, setValues] = useState({});
  const [presence, setPresence] = useState({});
  const [loadingConfig, setLoadingConfig] = useState(false);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  const refreshPresence = useCallback(() => {
    const next = {};
    for (const field of fields) {
      if (field.kind === "secret") next[field.key] = hasSecret(field.key);
    }
    setPresence(next);
  }, [fields]);

  useEffect(() => {
    let cancelled = false;
    const defaults = {};
    for (const field of fields) {
      if (field.kind === "secret") continue;
      defaults[field.key] = fieldDefaultValue(field);
    }
    setValues(defaults);
    refreshPresence();
    if (!readTool || fields.length === 0) return undefined;
    setLoadingConfig(true);
    callTool(readTool, {}, plugin.id)
      .then((response) => {
        if (cancelled) return;
        const data =
          response && Object.prototype.hasOwnProperty.call(response, "result")
            ? response.result
            : response;
        if (!data || typeof data !== "object") return;
        setValues((previous) => {
          const next = { ...previous };
          for (const field of fields) {
            if (field.kind === "secret") continue;
            const value = data[field.key];
            if (value === undefined || value === null) continue;
            if (fieldKind(field) === "boolean") {
              next[field.key] = fieldBoolean(value);
            } else if (typeof value === "object") {
              continue;
            } else {
              next[field.key] = String(value);
            }
          }
          return next;
        });
      })
      .catch(() => {
        /* keep the declared defaults when the read tool is unavailable */
      })
      .finally(() => {
        if (!cancelled) setLoadingConfig(false);
      });
    return () => {
      cancelled = true;
    };
  }, [plugin.id, readTool, fields, refreshPresence]);

  const setValue = (key, value) =>
    setValues((previous) => ({ ...previous, [key]: value }));

  const save = async () => {
    setSaving(true);
    setError("");
    setNotice("");
    try {
      const input = {};
      const secrets = [];
      for (const field of fields) {
        const raw = values[field.key];
        const kind = fieldKind(field);
        if (kind === "secret") {
          const secret = (raw || "").trim();
          if (secret) {
            secrets.push([field.key, secret]);
          } else if (field.required && !hasSecret(field.key)) {
            throw new Error("مقدار «" + field.label + "» الزامی است.");
          }
          continue;
        }
        if (kind === "boolean") {
          input[field.key] = fieldBoolean(raw);
          continue;
        }
        const text =
          raw === undefined || raw === null ? "" : String(raw).trim();
        if (text === "") {
          if (field.required) {
            throw new Error("مقدار «" + field.label + "» الزامی است.");
          }
          continue;
        }
        if (kind === "number") {
          const number = Number(text);
          if (!Number.isFinite(number)) {
            throw new Error("«" + field.label + "» باید عدد باشد.");
          }
          input[field.key] = number;
        } else {
          input[field.key] = text;
        }
      }
      // The plugin validates and stores the non-secret fields first, so a
      // rejected URL does not leave newly typed keys behind.
      if (saveTool && Object.keys(input).length > 0) {
        let result = await callTool(saveTool, input, plugin.id);
        if (result && result.requires_approval) {
          if (
            !(await confirm(
              "ذخیرهٔ تنظیمات نیاز به تأیید دارد. تأیید می‌کنید؟",
            ))
          ) {
            throw new Error("عملیات تأیید نشد.");
          }
          result = await callTool(
            saveTool,
            input,
            plugin.id,
            result.approval,
          );
        }
      }
      for (const [name, value] of secrets) saveSecret(name, value);
      if (secrets.length > 0) {
        setValues((previous) => {
          const next = { ...previous };
          for (const field of fields) {
            if (field.kind === "secret") next[field.key] = "";
          }
          return next;
        });
        refreshPresence();
      }
      setNotice("تنظیمات ذخیره شد.");
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setSaving(false);
    }
  };

  const loaded = plugin.loaded !== false;

  return html`
    <div class="stack">
      <div class="row-between">
        <button type="button" class="btn btn-ghost btn-small" onClick=${onBack}>
          ← بازگشت به افزونه‌ها
        </button>
        <span
          class=${"badge " +
          (plugin.status || (plugin.enabled ? "loaded" : "disabled"))}
        >
          ${plugin.status || (plugin.enabled ? "loaded" : "disabled")}
          ${plugin.version ? " • v" + plugin.version : ""}
        </span>
      </div>

      <section class="card stack">
        <div class="row-between">
          <h2>${plugin.id}</h2>
          <span class="muted">
            ${plugin.version ? "نسخه " + plugin.version : ""}
          </span>
        </div>
        ${plugin.roles && plugin.roles.length > 0
          ? html`<div class="row">
              ${plugin.roles.map(
                (role) =>
                  html`<span class="chip" key=${role}>${role}</span>`,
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
      </section>

      <section class="card stack">
        <h2>تنظیمات</h2>
        ${notice ? html`<div class="notice">${notice}</div>` : null}
        ${error ? html`<div class="error-box">${error}</div>` : null}
        ${fields.length === 0
          ? html`<p class="muted">
              این پلاگین فیلد تنظیماتی اعلام نکرده است.
            </p>`
          : !loaded
            ? html`<p class="muted">
                این پلاگین بارگذاری نشده است؛ برای تغییر تنظیمات ابتدا آن را
                فعال و سپس «بازخوانی» کنید.
              </p>`
            : html`
                ${loadingConfig
                  ? html`<p class="muted">در حال خواندن تنظیمات فعلی…</p>`
                  : null}
                ${fields.map((field) => {
                  const id = "cfg-" + plugin.id + "-" + field.key;
                  const kind = fieldKind(field);
                  const isSecret = kind === "secret";
                  const isUnknownKind = field.kind !== kind;
                  return html`
                    <div class="field" key=${field.key}>
                      <label for=${id}>
                        ${field.label}${field.required ? " *" : ""}
                      </label>
                      ${kind === "boolean"
                        ? html`<input
                            id=${id}
                            type="checkbox"
                            checked=${Boolean(values[field.key])}
                            onChange=${(event) =>
                              setValue(
                                field.key,
                                event.currentTarget.checked,
                              )}
                          />`
                        : html`<input
                            id=${id}
                            class="input"
                            dir="ltr"
                            type=${kind === "secret"
                              ? "password"
                              : kind === "number"
                                ? "number"
                                : "text"}
                            autocomplete="off"
                            value=${values[field.key] ?? ""}
                            placeholder=${isSecret && presence[field.key]
                              ? "ذخیره شده — برای تغییر مقدار جدید وارد کنید"
                              : field.default === undefined ||
                                  field.default === null ||
                                  typeof field.default === "object"
                                ? ""
                                : String(field.default)}
                            onInput=${(event) =>
                              setValue(
                                field.key,
                                event.currentTarget.value,
                              )}
                          />`}
                      ${field.hint
                        ? html`<span class="hint">${field.hint}</span>`
                        : null}
                      ${isUnknownKind
                        ? html`<span class="hint">
                            نوع فیلد «${field.kind}» در این نسخهٔ رابط کاربری
                            پشتیبانی نمی‌شود؛ به‌صورت متن نمایش داده شد.
                          </span>`
                        : null}
                      ${isSecret
                        ? html`<span class="hint">
                            ${presence[field.key]
                              ? "✓ در Keystore ذخیره شده است"
                              : "هنوز ذخیره نشده است"}
                          </span>`
                        : null}
                    </div>
                  `;
                })}
                <div class="row">
                  <button
                    type="button"
                    class="btn btn-primary"
                    disabled=${saving || loadingConfig}
                    onClick=${save}
                  >
                    ${saving ? "در حال ذخیره…" : "ذخیرهٔ تنظیمات"}
                  </button>
                </div>
              `}
      </section>

      <section class="card stack">
        <h2>مدیریت</h2>
        <div class="plugin-actions">
          <button
            type="button"
            class="btn btn-small"
            onClick=${() => onToggle(plugin)}
          >
            ${plugin.enabled ? "غیرفعال کردن" : "فعال کردن"}
          </button>
          <button
            type="button"
            class="btn btn-small btn-danger"
            onClick=${() => onRemove(plugin)}
          >
            حذف
          </button>
        </div>
      </section>
    </div>
  `;
}

function PluginsPage() {
  const [plugins, setPlugins] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [catalog, setCatalog] = useState(null);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogError, setCatalogError] = useState("");
  const [selectedId, setSelectedId] = useState("");
  const confirmDialog = useConfirm();

  const withApproval = useCallback(
    async (path, method, body) => {
      let result = await api(path, { method, body: body || {} });
      if (result && result.requires_approval) {
        if (
          !(await confirmDialog.confirm(
            "این عملیات نیاز به تأیید دارد. تأیید می‌کنید؟",
          ))
        ) {
          throw new Error("عملیات تأیید نشد.");
        }
        result = await api(path, {
          method,
          body: { ...(body || {}), approval: result.approval },
        });
      }
      return result;
    },
    [confirmDialog],
  );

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
      await withApproval(
        "/plugins/" + encodeURIComponent(plugin.id) + "/" + action,
        "POST",
        {},
      );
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
      !(await confirmDialog.confirm("پلاگین " + plugin.id + " حذف شود؟"))
    ) {
      return;
    }
    setBusy(plugin.id);
    setNotice("");
    try {
      const path = "/plugins/" + encodeURIComponent(plugin.id);
      await withApproval(path, "DELETE", {});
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
      await withApproval("/plugins/reload", "POST", {});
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
      await withApproval("/plugins/install", "POST", {
        url: pkg.url,
        sha256: pkg.sha256,
        overwrite: true,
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

  const selectedPlugin = useMemo(
    () => plugins.find((plugin) => plugin.id === selectedId) || null,
    [plugins, selectedId],
  );

  if (selectedPlugin) {
    return html`
      <div class="stack">
        <${PluginDetail}
          key=${selectedPlugin.id}
          plugin=${selectedPlugin}
          confirm=${confirmDialog.confirm}
          onBack=${() => setSelectedId("")}
          onToggle=${toggle}
          onRemove=${remove}
        />
        ${confirmDialog.pending
          ? html`<${ConfirmDialog}
              message=${confirmDialog.pending}
              onDecide=${confirmDialog.decide}
            />`
          : null}
      </div>
    `;
  }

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
        ${plugins.length > 0
          ? html`<p class="muted">
              برای دیدن صفحهٔ تنظیمات، روی پلاگین بزنید.
            </p>`
          : null}
        ${loading && plugins.length === 0
          ? html`<p class="muted">در حال بارگذاری…</p>`
          : plugins.length === 0
            ? html`<div class="empty">هیچ پلاگینی نصب نیست.</div>`
            : plugins.map(
                (plugin) => html`
                  <div
                    class="plugin-card clickable"
                    key=${plugin.id}
                    role="button"
                    tabindex="0"
                    onClick=${() => setSelectedId(plugin.id)}
                    onKeyDown=${(event) => {
                      if (event.key === "Enter" || event.key === " ") {
                        event.preventDefault();
                        setSelectedId(plugin.id);
                      }
                    }}
                  >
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
                        class="btn btn-small btn-primary"
                        onClick=${(event) => {
                          event.stopPropagation();
                          setSelectedId(plugin.id);
                        }}
                      >
                        تنظیمات
                      </button>
                      <button
                        type="button"
                        class="btn btn-small"
                        disabled=${!!busy}
                        onClick=${(event) => {
                          event.stopPropagation();
                          toggle(plugin);
                        }}
                      >
                        ${plugin.enabled ? "غیرفعال کردن" : "فعال کردن"}
                      </button>
                      <button
                        type="button"
                        class="btn btn-small btn-danger"
                        disabled=${!!busy}
                        onClick=${(event) => {
                          event.stopPropagation();
                          remove(plugin);
                        }}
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
      ${confirmDialog.pending
        ? html`<${ConfirmDialog}
            message=${confirmDialog.pending}
            onDecide=${confirmDialog.decide}
          />`
        : null}
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* Packages                                                            */
/* ------------------------------------------------------------------ */

function PackagesPage() {
  const [data, setData] = useState(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [catalogUrl, setCatalogUrl] = useState("");
  const [catalogPlugins, setCatalogPlugins] = useState([]);
  const confirmDialog = useConfirm();

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [packagesResult, catalogResult] = await Promise.allSettled([
        api("/packages"),
        api("/catalog"),
      ]);
      if (packagesResult.status === "rejected") {
        throw packagesResult.reason;
      }
      const response = packagesResult.value;
      const result = (response && response.result) || null;
      setData(result);
      setCatalogUrl((result && result.catalog_url) || "");
      const catalog =
        catalogResult.status === "fulfilled"
          ? (catalogResult.value && catalogResult.value.result) || null
          : null;
      setCatalogPlugins(
        catalog && Array.isArray(catalog.packages)
          ? catalog.packages.filter((pkg) => pkg && pkg.kind === "plugin")
          : [],
      );
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const withApproval = useCallback(async (path, body) => {
    const first = await api(path, { method: "POST", body });
    if (first && first.requires_approval) {
      if (
        !(await confirmDialog.confirm(
          "این عملیات نیاز به تأیید دارد. تأیید می‌کنید؟",
        ))
      ) {
        throw new Error("عملیات تأیید نشد.");
      }
      return await api(path, {
        method: "POST",
        body: { ...body, approval: first.approval },
      });
    }
    return first;
  }, [confirmDialog]);

  const installCore = async () => {
    setBusy("install-core");
    setNotice("");
    try {
      await withApproval("/packages/core/install", {
        channel: (data && data.channel) || "stable",
      });
      setNotice("بستهٔ core نصب/به‌روزرسانی شد.");
      await load();
    } catch (caught) {
      setNotice("نصب ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const rollbackCore = async () => {
    setBusy("rollback-core");
    setNotice("");
    try {
      await withApproval("/packages/core/rollback", {});
      setNotice("بستهٔ core به نسخهٔ قبلی برگشت.");
      await load();
    } catch (caught) {
      setNotice("برگشت ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const installUi = async () => {
    setBusy("install-ui");
    setNotice("");
    try {
      await withApproval("/packages/ui/install", {
        channel: (data && data.channel) || "stable",
      });
      setNotice("بستهٔ UI نصب/به‌روزرسانی شد.");
      await load();
    } catch (caught) {
      setNotice("نصب UI ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const rollbackUi = async () => {
    setBusy("rollback-ui");
    setNotice("");
    try {
      await withApproval("/packages/ui/rollback", {});
      setNotice("بستهٔ UI به نسخهٔ قبلی برگشت.");
      await load();
    } catch (caught) {
      setNotice("برگشت UI ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const saveCatalog = async () => {
    setBusy("catalog");
    setNotice("");
    try {
      await withApproval("/packages/catalog", { url: catalogUrl.trim() });
      setNotice("آدرس کاتالوگ ذخیره شد.");
      await load();
    } catch (caught) {
      setNotice("ذخیرهٔ آدرس کاتالوگ ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const installPlugin = async (id) => {
    setBusy("install-" + id);
    setNotice("");
    try {
      await withApproval("/packages/" + encodeURIComponent(id) + "/install", {
        channel: (data && data.channel) || "stable",
      });
      setNotice("پلاگین نصب/به‌روزرسانی شد: " + id);
      await load();
    } catch (caught) {
      setNotice("نصب پلاگین ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const rollbackPlugin = async (id) => {
    setBusy("rollback-" + id);
    setNotice("");
    try {
      await withApproval("/packages/" + encodeURIComponent(id) + "/rollback", {});
      setNotice("پلاگین به نسخهٔ قبلی برگشت: " + id);
      await load();
    } catch (caught) {
      setNotice("برگشت پلاگین ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const setChannel = async (channel) => {
    setBusy("channel-" + channel);
    setNotice("");
    try {
      await withApproval("/packages/core/channel", { channel });
      setNotice("کانال به " + channel + " تغییر کرد.");
      await load();
    } catch (caught) {
      setNotice("تغییر کانال ناموفق: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const core = data && Array.isArray(data.core) ? data.core : [];
  const ui = data && Array.isArray(data.ui) ? data.ui : [];
  const plugins = data && Array.isArray(data.plugins) ? data.plugins : [];
  const channel = (data && data.channel) || "stable";
  const installedIds = new Set(plugins.map((pkg) => pkg.id));
  const availablePlugins = catalogPlugins.filter(
    (pkg) => !installedIds.has(pkg.id),
  );

  return html`
    <div class="stack">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}

      <section class="card stack">
        <div class="row-between">
          <h2>بسته‌ها</h2>
          <button
            type="button"
            class="btn btn-ghost btn-small"
            disabled=${loading}
            onClick=${load}
          >
            به‌روزرسانی
          </button>
        </div>
        <div class="row">
          <span>کانال:</span>
          <button
            type="button"
            class=${"btn btn-small" + (channel === "stable" ? " btn-primary" : "")}
            disabled=${!!busy}
            onClick=${() => setChannel("stable")}
          >
            stable
          </button>
          <button
            type="button"
            class=${"btn btn-small" + (channel === "dev" ? " btn-primary" : "")}
            disabled=${!!busy}
            onClick=${() => setChannel("dev")}
          >
            dev
          </button>
        </div>
        <p class="muted">
          کانال فعلی: <strong>${channel}</strong>
        </p>
        <div class="row">
          <input
            class="input grow"
            dir="ltr"
            type="url"
            aria-label="آدرس کاتالوگ"
            placeholder="https://.../catalog-v2.json"
            value=${catalogUrl}
            onInput=${(event) => setCatalogUrl(event.currentTarget.value)}
          />
          <button
            type="button"
            class="btn btn-ghost btn-small"
            disabled=${!!busy || !catalogUrl.trim()}
            onClick=${saveCatalog}
          >
            ${busy === "catalog" ? "در حال ذخیره…" : "ذخیرهٔ کاتالوگ"}
          </button>
        </div>
      </section>

      <section class="card stack">
        <div class="row-between">
          <h2>هسته (core)</h2>
          <div class="row">
            <button
              type="button"
              class="btn btn-primary btn-small"
              disabled=${!!busy}
              onClick=${installCore}
            >
              ${busy === "install-core" ? "در حال نصب…" : "نصب / به‌روزرسانی"}
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${!!busy}
              onClick=${rollbackCore}
            >
              ${busy === "rollback-core" ? "در حال برگشت…" : "برگشت"}
            </button>
          </div>
        </div>
        ${loading && core.length === 0
          ? html`<p class="muted">در حال بارگذاری…</p>`
          : core.length === 0
            ? html`<div class="empty">هسته‌ای نصب نیست.</div>`
            : core.map(
                (pkg) => html`
                  <div class="list-item" key=${"core-" + (pkg.slot || pkg.version)}>
                    <div class="grow">
                      <div class="item-title">
                        ${pkg.name || pkg.id}
                        <span class="badge">${pkg.version || "—"}</span>
                        <span class="badge">${pkg.state || pkg.slot || ""}</span>
                      </div>
                      <div class="item-sub">
                        ${pkg.id} • ABI ${pkg.abi || "—"} • کانال ${pkg.channel || channel}
                      </div>
                    </div>
                  </div>
                `,
              )}
      </section>

      <section class="card stack">
        <div class="row-between">
          <h2>رابط کاربری (ui)</h2>
          <div class="row">
            <button
              type="button"
              class="btn btn-primary btn-small"
              disabled=${!!busy}
              onClick=${installUi}
            >
              ${busy === "install-ui" ? "در حال نصب…" : "نصب / به‌روزرسانی"}
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${!!busy}
              onClick=${rollbackUi}
            >
              ${busy === "rollback-ui" ? "در حال برگشت…" : "برگشت"}
            </button>
          </div>
        </div>
        ${ui.length === 0
          ? html`<div class="empty">UI نصب نیست.</div>`
          : ui.map(
              (pkg) => html`
                <div class="list-item" key="ui">
                  <div class="grow">
                    <div class="item-title">
                      ${pkg.name || "Default UI"}
                      <span class="badge">${pkg.version || "—"}</span>
                    </div>
                    <div class="item-sub">${pkg.state || "installed"} • کانال ${pkg.channel || channel}</div>
                  </div>
                </div>
              `,
            )}
      </section>

      <section class="card stack">
        <h2>پلاگین‌ها (${faNumber(plugins.length)})</h2>
        ${plugins.length === 0
          ? html`<div class="empty">پلاگینی نصب نیست.</div>`
          : plugins.map(
              (pkg) => html`
                <div class="list-item row-between" key=${"pkg-" + pkg.id}>
                  <div class="grow">
                    <div class="item-title">
                      ${pkg.name || pkg.id}
                      <span class="badge">${pkg.version || "—"}</span>
                    </div>
                    <div class="item-sub">${pkg.state || ""} • کانال ${pkg.channel || channel}</div>
                  </div>
                  <div class="row">
                    <button
                      type="button"
                      class="btn btn-primary btn-small"
                      disabled=${!!busy}
                      onClick=${() => installPlugin(pkg.id)}
                    >
                      ${busy === "install-" + pkg.id ? "در حال نصب…" : "نصب / به‌روزرسانی"}
                    </button>
                    <button
                      type="button"
                      class="btn btn-ghost btn-small"
                      disabled=${!!busy}
                      onClick=${() => rollbackPlugin(pkg.id)}
                    >
                      ${busy === "rollback-" + pkg.id ? "در حال برگشت…" : "برگشت"}
                    </button>
                  </div>
                </div>
              `,
            )}
      </section>

      ${availablePlugins.length > 0
        ? html`
            <section class="card stack">
              <h2>پلاگین‌های کاتالوگ (${faNumber(availablePlugins.length)})</h2>
              ${availablePlugins.map(
                (pkg) => html`
                  <div class="list-item row-between" key=${"catalog-" + pkg.id}>
                    <div class="grow">
                      <div class="item-title">
                        ${pkg.name || pkg.id}
                        <span class="badge">${pkg.version || "—"}</span>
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
                      onClick=${() => installPlugin(pkg.id)}
                    >
                      ${busy === "install-" + pkg.id ? "در حال نصب…" : "نصب"}
                    </button>
                  </div>
                `,
              )}
            </section>
          `
        : null}
      ${confirmDialog.pending
        ? html`<${ConfirmDialog}
            message=${confirmDialog.pending}
            onDecide=${confirmDialog.decide}
          />`
        : null}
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
/* Files                                                               */
/* ------------------------------------------------------------------ */

function filesNormalizePath(input) {
  const raw = String(input == null ? "" : input).replace(/\\/g, "/");
  const parts = [];
  for (const segment of raw.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      throw new Error("مسیر نامعتبر است: استفاده از «..» مجاز نیست.");
    }
    parts.push(segment);
  }
  return parts.join("/");
}

function filesJoinPath(dir, name) {
  const rawName = String(name == null ? "" : name).trim().replace(/\\/g, "/");
  if (!rawName) throw new Error("نام خالی است.");
  if (rawName.startsWith("/")) throw new Error("نام نباید با / شروع شود.");
  const part = filesNormalizePath(rawName);
  if (!part) throw new Error("نام نامعتبر است.");
  const base = filesNormalizePath(dir);
  return base ? base + "/" + part : part;
}

function filesResolveInDir(dir, raw) {
  const value = String(raw == null ? "" : raw).trim().replace(/\\/g, "/");
  if (!value) throw new Error("مسیر خالی است.");
  if (value.startsWith("/")) {
    const rooted = filesNormalizePath(value.slice(1));
    if (!rooted) throw new Error("مسیر نامعتبر است.");
    return rooted;
  }
  return filesJoinPath(dir, value);
}

function filesParentPath(path) {
  const normalized = filesNormalizePath(path);
  if (!normalized) return "";
  const parts = normalized.split("/");
  parts.pop();
  return parts.join("/");
}

function filesBaseName(path) {
  const normalized = filesNormalizePath(path);
  if (!normalized) return "";
  return normalized.split("/").pop();
}

function filesFormatSize(size) {
  const value = Number(size);
  if (!Number.isFinite(value) || value < 0) return "—";
  if (value < 1024) return faNumber(Math.round(value)) + " بایت";
  if (value < 1024 * 1024) {
    return faNumber(Math.round((value / 1024) * 10) / 10) + " کیلوبایت";
  }
  return (
    faNumber(Math.round((value / (1024 * 1024)) * 10) / 10) + " مگابایت"
  );
}

function filesBytesToBase64(bytes) {
  let binary = "";
  const chunk = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    const slice = bytes.subarray(offset, offset + chunk);
    binary += String.fromCharCode.apply(null, slice);
  }
  return btoa(binary);
}

function filesBase64ToBytes(value) {
  const binary = atob(String(value || ""));
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

function filesTextToBase64(text) {
  return filesBytesToBase64(new TextEncoder().encode(String(text)));
}

function filesBase64ToText(value) {
  return new TextDecoder().decode(filesBase64ToBytes(value));
}

function FilesPage() {
  const [currentDir, setCurrentDir] = useState("");
  const [entries, setEntries] = useState([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [selected, setSelected] = useState(null);
  const [editorText, setEditorText] = useState("");
  const [dirty, setDirty] = useState(false);
  const [newFolder, setNewFolder] = useState("");
  const [newFileName, setNewFileName] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [searchResults, setSearchResults] = useState(null);
  const [moveTo, setMoveTo] = useState("");
  const [importUrl, setImportUrl] = useState("");
  const [importPath, setImportPath] = useState("");
  const confirmDialog = useConfirm();
  const confirm = confirmDialog.confirm;

  const loadDir = useCallback(async (dir) => {
    setLoading(true);
    setError("");
    try {
      const target = filesNormalizePath(dir);
      const response = await api("/files?path=" + encodeURIComponent(target));
      const result = (response && response.result) || {};
      const list = Array.isArray(result.entries) ? [...result.entries] : [];
      list.sort((left, right) => {
        const leftDir = left && left.kind === "dir" ? 0 : 1;
        const rightDir = right && right.kind === "dir" ? 0 : 1;
        if (leftDir !== rightDir) return leftDir - rightDir;
        return String((left && left.name) || "").localeCompare(
          String((right && right.name) || ""),
          "fa",
        );
      });
      setEntries(list);
      setCurrentDir(
        result.path !== undefined && result.path !== null
          ? String(result.path)
          : target,
      );
    } catch (caught) {
      setError(errorMessage(caught));
      setEntries([]);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadDir("");
  }, [loadDir]);

  const withApproval = useCallback(
    async (path, method, body, message) => {
      let response = await api(path, { method, body });
      if (response && response.requires_approval) {
        const approved = await confirm(
          message || "این عملیات نیاز به تأیید دارد. تأیید می‌کنید؟",
        );
        if (!approved) throw new Error("عملیات تأیید نشد.");
        response = await api(path, {
          method,
          body: { ...body, approval: response.approval },
        });
      }
      if (response && Object.prototype.hasOwnProperty.call(response, "result")) {
        return response.result;
      }
      return response;
    },
    [confirm],
  );

  const enterDir = async (dir) => {
    let target;
    try {
      target = filesNormalizePath(dir);
    } catch (caught) {
      setError(errorMessage(caught));
      return;
    }
    setSelected(null);
    setEditorText("");
    setDirty(false);
    setMoveTo("");
    setNewFolder("");
    setNewFileName("");
    setImportPath("");
    setSearchQuery("");
    setSearchResults(null);
    setNotice("");
    await loadDir(target);
  };

  const runSearch = async (event) => {
    if (event && event.preventDefault) event.preventDefault();
    const query = searchQuery.trim();
    if (!query) {
      setError("عبارت جستجو را وارد کنید.");
      return;
    }
    setSearching(true);
    setError("");
    setNotice("");
    try {
      const response = await api(
        "/files/search?path=" +
          encodeURIComponent(currentDir) +
          "&q=" +
          encodeURIComponent(query),
      );
      const result = (response && response.result) || {};
      setSearchResults(Array.isArray(result.matches) ? result.matches : []);
    } catch (caught) {
      setSearchResults(null);
      setError(errorMessage(caught));
    } finally {
      setSearching(false);
    }
  };

  const openFile = async (entry) => {
    if (!entry || !entry.path) return;
    setBusy("open");
    setError("");
    setNotice("");
    try {
      const response = await api(
        "/files/content?path=" + encodeURIComponent(entry.path),
      );
      const result = (response && response.result) || {};
      const path = result.path ? String(result.path) : String(entry.path);
      const size =
        typeof result.size === "number"
          ? result.size
          : typeof entry.size === "number"
            ? entry.size
            : 0;
      if (result.is_text) {
        const text = filesBase64ToText(result.content_b64 || "");
        setSelected({ path, size, is_text: true, binary_b64: "" });
        setEditorText(text);
        setDirty(false);
        setMoveTo(path);
      } else {
        setSelected({
          path,
          size,
          is_text: false,
          binary_b64: result.content_b64 || "",
        });
        setEditorText("");
        setDirty(false);
        setMoveTo(path);
        setNotice("این فایل باینری است و امکان ویرایش متنی ندارد.");
      }
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const saveSelected = async () => {
    if (!selected || !selected.is_text) {
      setError("فایل متنی برای ذخیره انتخاب نشده است.");
      return;
    }
    setBusy("save");
    setError("");
    setNotice("");
    try {
      const result = await withApproval(
        "/files/content",
        "PUT",
        {
          path: selected.path,
          content_b64: filesTextToBase64(editorText),
        },
        "ذخیرهٔ تغییرات فایل «" + selected.path + "» تأیید می‌شود؟",
      );
      const savedSize =
        result && typeof result.size === "number"
          ? result.size
          : new TextEncoder().encode(editorText).length;
      setSelected((previous) =>
        previous ? { ...previous, size: savedSize } : previous,
      );
      setDirty(false);
      setNotice("فایل ذخیره شد: " + selected.path);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const downloadSelected = () => {
    if (!selected) {
      setError("فایلی برای دانلود انتخاب نشده است.");
      return;
    }
    setError("");
    setNotice("");
    try {
      const bytes = selected.is_text
        ? new TextEncoder().encode(editorText)
        : filesBase64ToBytes(selected.binary_b64 || "");
      const blob = new Blob([bytes], {
        type: selected.is_text
          ? "text/plain;charset=utf-8"
          : "application/octet-stream",
      });
      const objectUrl = URL.createObjectURL(blob);
      const fileName = filesBaseName(selected.path) || "file";
      const link = document.createElement("a");
      link.href = objectUrl;
      link.download = fileName;
      document.body.appendChild(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(objectUrl), 1000);
      setNotice("دانلود آغاز شد: " + fileName);
    } catch (caught) {
      setError(errorMessage(caught));
    }
  };

  const exportSelected = async () => {
    if (!selected) {
      setError("فایلی برای ذخیره انتخاب نشده است.");
      return;
    }
    setBusy("export");
    setError("");
    setNotice("");
    try {
      const result = await withApproval(
        "/files/export",
        "POST",
        { path: selected.path },
        "ذخیرهٔ فایل «" + selected.path + "» در Downloads تأیید می‌شود؟",
      );
      const location =
        (result && (result.location || result.path || result.name)) ||
        "Downloads/rustaishop";
      setNotice("فایل در Downloads ذخیره شد: " + location);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const deleteSelected = async () => {
    if (!selected) return;
    const target = selected.path;
    setBusy("delete-selected");
    setError("");
    setNotice("");
    try {
      await withApproval(
        "/files",
        "DELETE",
        { path: target, recursive: false },
        "حذف فایل «" + target + "» تأیید می‌شود؟",
      );
      setSelected(null);
      setEditorText("");
      setDirty(false);
      setMoveTo("");
      setNotice("فایل حذف شد: " + target);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const deleteEntry = async (entry) => {
    if (!entry || !entry.path) return;
    const isDir = entry.kind === "dir";
    setBusy("delete:" + entry.path);
    setError("");
    setNotice("");
    try {
      await withApproval(
        "/files",
        "DELETE",
        { path: entry.path, recursive: isDir },
        "حذف " +
          (isDir ? "پوشه" : "فایل") +
          " «" +
          entry.path +
          "»" +
          (isDir ? " و همهٔ محتویاتش " : " ") +
          "تأیید می‌شود؟",
      );
      if (
        selected &&
        (selected.path === entry.path ||
          (isDir && selected.path.startsWith(entry.path + "/")))
      ) {
        setSelected(null);
        setEditorText("");
        setDirty(false);
        setMoveTo("");
      }
      setNotice("حذف شد: " + entry.path);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const createFolder = async () => {
    const name = newFolder.trim();
    if (!name) {
      setError("نام پوشه را وارد کنید.");
      return;
    }
    setBusy("mkdir");
    setError("");
    setNotice("");
    try {
      const target = filesJoinPath(currentDir, name);
      if (entries.some((entry) => entry.path === target)) {
        throw new Error("«" + target + "» از قبل وجود دارد.");
      }
      await withApproval(
        "/files/mkdir",
        "POST",
        { path: target },
        "ساخت پوشهٔ «" + target + "» تأیید می‌شود؟",
      );
      setNewFolder("");
      setNotice("پوشه ساخته شد: " + target);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const createFile = async () => {
    const name = newFileName.trim();
    if (!name) {
      setError("نام فایل را وارد کنید.");
      return;
    }
    if (/[\\/]$/.test(name)) {
      setError("نام فایل نامعتبر است.");
      return;
    }
    setBusy("create-file");
    setError("");
    setNotice("");
    try {
      const target = filesJoinPath(currentDir, name);
      if (entries.some((entry) => entry.path === target)) {
        throw new Error("«" + target + "» از قبل وجود دارد.");
      }
      await withApproval(
        "/files/content",
        "PUT",
        { path: target, content_b64: "" },
        "ساخت فایل «" + target + "» تأیید می‌شود؟",
      );
      setNewFileName("");
      setNotice("فایل ساخته شد: " + target);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const uploadFile = async (event) => {
    const input = event.currentTarget;
    const file = input.files && input.files[0];
    if (!file) return;
    setBusy("upload");
    setError("");
    setNotice("");
    try {
      const target = filesJoinPath(currentDir, file.name);
      const buffer = await file.arrayBuffer();
      const contentB64 = filesBytesToBase64(new Uint8Array(buffer));
      await withApproval(
        "/files/upload",
        "POST",
        { path: target, content_b64: contentB64 },
        "بارگذاری فایل «" + target + "» تأیید می‌شود؟",
      );
      setNotice("فایل بارگذاری شد: " + target);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      try {
        input.value = "";
      } catch (_) {
        /* the file input may already be gone */
      }
      setBusy("");
    }
  };

  const moveOrCopySelected = async (mode) => {
    if (!selected) {
      setError("فایلی انتخاب نشده است.");
      return;
    }
    setBusy(mode);
    setError("");
    setNotice("");
    try {
      const from = selected.path;
      const to = filesNormalizePath(moveTo);
      if (!to) throw new Error("مسیر مقصد را وارد کنید.");
      if (to === from) throw new Error("مسیر مقصد با مسیر فعلی یکسان است.");
      const isMove = mode === "move";
      await withApproval(
        isMove ? "/files/move" : "/files/copy",
        "POST",
        { from, to },
        (isMove ? "انتقال/تغییر نام" : "کپی") +
          " «" +
          from +
          "» به «" +
          to +
          "» تأیید می‌شود؟",
      );
      if (isMove) {
        setSelected(null);
        setEditorText("");
        setDirty(false);
        setMoveTo("");
      }
      setNotice((isMove ? "منتقل شد: " : "کپی شد: ") + from + " → " + to);
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const importFile = async () => {
    const url = importUrl.trim();
    if (!url) {
      setError("نشانی فایل را وارد کنید.");
      return;
    }
    if (!/^https:\/\//i.test(url)) {
      setError("فقط نشانی‌های HTTPS مجاز هستند.");
      return;
    }
    setBusy("import");
    setError("");
    setNotice("");
    try {
      const body = { url };
      const destination = importPath.trim();
      if (destination) body.path = filesResolveInDir(currentDir, destination);
      await withApproval(
        "/files/import",
        "POST",
        body,
        "دریافت فایل از نشانی «" + url + "» تأیید می‌شود؟",
      );
      setImportUrl("");
      setImportPath("");
      setNotice("فایل از نشانی دریافت شد.");
      await loadDir(currentDir);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  return html`
    <div class="stack files-page">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}

      <section class="card stack files-browser">
        <div class="row-between">
          <h2>فایل‌ها</h2>
          <div class="row">
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${!!busy || loading || !currentDir}
              onClick=${() => enterDir(filesParentPath(currentDir))}
            >
              ⬆ بالا
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-small"
              disabled=${!!busy || loading}
              onClick=${() => loadDir(currentDir)}
            >
              ${loading ? "در حال بارگذاری…" : "به‌روزرسانی"}
            </button>
          </div>
        </div>
        <div class="files-path">
          <span class="muted">مسیر جاری:</span>
          <code dir="ltr">${currentDir || "/"}</code>
        </div>
        <form class="row files-search" onSubmit=${runSearch}>
          <input
            class="input grow"
            type="search"
            aria-label="جستجو در فایل‌ها"
            placeholder="جستجو در پوشهٔ جاری…"
            value=${searchQuery}
            disabled=${!!busy || searching}
            onInput=${(event) => setSearchQuery(event.currentTarget.value)}
          />
          <button
            type="submit"
            class="btn btn-small"
            disabled=${!!busy || searching}
          >
            ${searching ? "در حال جستجو…" : "جستجو"}
          </button>
          ${searchResults !== null
            ? html`<button
                type="button"
                class="btn btn-ghost btn-small"
                disabled=${searching}
                onClick=${() => {
                  setSearchResults(null);
                  setSearchQuery("");
                }}
              >
                پاک کردن نتایج
              </button>`
            : null}
        </form>
        ${searchResults !== null
          ? html`
              <div class="files-results">
                <div class="item-title">
                  نتایج جستجو (${faNumber(searchResults.length)})
                </div>
                ${searchResults.length === 0
                  ? html`<div class="empty">موردی یافت نشد.</div>`
                  : searchResults.map(
                      (match, index) => html`
                        <button
                          key=${(match.path || "") +
                          ":" +
                          (match.line || 0) +
                          ":" +
                          index}
                          type="button"
                          class="files-match"
                          disabled=${!!busy}
                          onClick=${() =>
                            openFile({
                              path: match.path,
                              size: undefined,
                            })}
                        >
                          <span class="files-match-loc" dir="ltr">
                            ${match.path}:${match.line}
                          </span>
                          <span class="files-match-preview" dir="auto">
                            ${match.preview || ""}
                          </span>
                        </button>
                      `,
                    )}
              </div>
            `
          : null}
        ${loading && entries.length === 0
          ? html`<p class="muted">در حال بارگذاری…</p>`
          : entries.length === 0
            ? html`<div class="empty">این پوشه خالی است.</div>`
            : html`
                <div class="files-list">
                  ${entries.map((entry) => {
                    const entryPath = entry.path || entry.name || "";
                    const isDir = entry.kind === "dir";
                    const isSelected =
                      selected && selected.path === entry.path;
                    return html`
                      <div class="list-item files-row" key=${entryPath}>
                        <button
                          type="button"
                          class=${"files-entry" +
                          (isSelected ? " selected" : "")}
                          disabled=${!!busy || loading}
                          title=${isDir ? "باز کردن پوشه" : "باز کردن فایل"}
                          onClick=${() =>
                            isDir ? enterDir(entry.path) : openFile(entry)}
                        >
                          <span class="files-icon" aria-hidden="true">
                            ${isDir ? "📁" : "📄"}
                          </span>
                          <span class="files-entry-body grow">
                            <span class="files-entry-name" dir="auto">
                              ${entry.name}
                            </span>
                            <span class="files-entry-meta">
                              ${isDir ? "پوشه" : filesFormatSize(entry.size)}
                            </span>
                          </span>
                        </button>
                        ${isDir
                          ? html`<button
                              type="button"
                              class="btn btn-small btn-danger"
                              disabled=${!!busy}
                              onClick=${() => deleteEntry(entry)}
                            >
                              حذف
                            </button>`
                          : null}
                      </div>
                    `;
                  })}
                </div>
              `}
      </section>

      <section class="card stack files-create">
        <h2>ساخت و بارگذاری</h2>
        <div class="field">
          <label for="files-new-folder">نام پوشهٔ جدید (در پوشهٔ جاری)</label>
          <div class="row files-inline">
            <input
              id="files-new-folder"
              class="input grow"
              dir="auto"
              placeholder="مثلاً backup"
              value=${newFolder}
              disabled=${!!busy}
              onInput=${(event) => setNewFolder(event.currentTarget.value)}
            />
            <button
              type="button"
              class="btn btn-small"
              disabled=${!!busy}
              onClick=${createFolder}
            >
              ${busy === "mkdir" ? "در حال ساخت…" : "ساخت پوشه"}
            </button>
          </div>
        </div>
        <div class="field">
          <label for="files-new-file">نام فایل جدید (در پوشهٔ جاری)</label>
          <div class="row files-inline">
            <input
              id="files-new-file"
              class="input grow"
              dir="auto"
              placeholder="مثلاً notes.txt"
              value=${newFileName}
              disabled=${!!busy}
              onInput=${(event) => setNewFileName(event.currentTarget.value)}
            />
            <button
              type="button"
              class="btn btn-small"
              disabled=${!!busy}
              onClick=${createFile}
            >
              ${busy === "create-file" ? "در حال ساخت…" : "ساخت فایل"}
            </button>
          </div>
          <span class="hint">
            فایل خالی ساخته می‌شود؛ سپس می‌توانید آن را برای ویرایش باز کنید.
          </span>
        </div>
        <div class="field">
          <label for="files-upload">بارگذاری فایل از دستگاه</label>
          <input
            id="files-upload"
            class="files-upload"
            type="file"
            disabled=${!!busy}
            onChange=${uploadFile}
          />
          <span class="hint">
            فایل در پوشهٔ جاری بارگذاری می‌شود${busy === "upload" ? "…" : "."}
          </span>
        </div>
      </section>

      ${selected
        ? html`
            <section class="card stack files-editor">
              <div class="row-between">
                <h2>${selected.is_text ? "ویرایش فایل" : "فایل انتخاب‌شده"}</h2>
                <span class="badge">${filesFormatSize(selected.size)}</span>
              </div>
              <div class="files-path">
                <span class="muted">فایل:</span>
                <code dir="ltr">${selected.path}</code>
              </div>
              ${selected.is_text
                ? html`
                    <div class="field">
                      <label for="files-editor-text">
                        محتوا
                        ${dirty
                          ? html`<span class="badge stopped">ذخیره‌نشده</span>`
                          : html`<span class="badge ok">ذخیره‌شده</span>`}
                      </label>
                      <textarea
                        id="files-editor-text"
                        class="textarea files-textarea"
                        dir="auto"
                        spellcheck="false"
                        value=${editorText}
                        disabled=${!!busy}
                        onInput=${(event) => {
                          setEditorText(event.currentTarget.value);
                          setDirty(true);
                        }}
                      ></textarea>
                    </div>
                  `
                : html`<div class="warn-box">
                    این فایل باینری است و امکان ویرایش متنی ندارد. می‌توانید آن
                    را دانلود، در Downloads ذخیره یا حذف کنید.
                  </div>`}
              <div class="row files-actions">
                ${selected.is_text
                  ? html`<button
                      type="button"
                      class="btn btn-primary btn-small"
                      disabled=${!!busy}
                      onClick=${saveSelected}
                    >
                      ${busy === "save" ? "در حال ذخیره…" : "ذخیره"}
                    </button>`
                  : null}
                <button
                  type="button"
                  class="btn btn-small"
                  disabled=${!!busy}
                  onClick=${downloadSelected}
                >
                  دانلود
                </button>
                <button
                  type="button"
                  class="btn btn-small"
                  disabled=${!!busy}
                  onClick=${exportSelected}
                >
                  ${busy === "export"
                    ? "در حال ذخیره در Downloads…"
                    : "ذخیره در Downloads"}
                </button>
                <button
                  type="button"
                  class="btn btn-small btn-danger"
                  disabled=${!!busy}
                  onClick=${deleteSelected}
                >
                  حذف
                </button>
              </div>
              <div class="files-move stack">
                <div class="field">
                  <label for="files-move-target">
                    مسیر مقصد برای انتقال / کپی (نسبت به ریشهٔ فایل‌ها)
                  </label>
                  <input
                    id="files-move-target"
                    class="input"
                    dir="ltr"
                    placeholder="archive/notes.txt"
                    value=${moveTo}
                    disabled=${!!busy}
                    onInput=${(event) => setMoveTo(event.currentTarget.value)}
                  />
                  <span class="hint">
                    برای تغییر نام در همین پوشه، بخش نام فایل را تغییر دهید.
                  </span>
                </div>
                <div class="row">
                  <button
                    type="button"
                    class="btn btn-small"
                    disabled=${!!busy}
                    onClick=${() => moveOrCopySelected("move")}
                  >
                    ${busy === "move"
                      ? "در حال انتقال…"
                      : "انتقال / تغییر نام"}
                  </button>
                  <button
                    type="button"
                    class="btn btn-small"
                    disabled=${!!busy}
                    onClick=${() => moveOrCopySelected("copy")}
                  >
                    ${busy === "copy" ? "در حال کپی…" : "کپی"}
                  </button>
                </div>
              </div>
            </section>
          `
        : html`<div class="empty files-empty-editor">
            برای ویرایش یا دانلود، روی یک فایل کلیک کنید.
          </div>`}

      <section class="card stack files-import">
        <h2>دریافت از نشانی</h2>
        <div class="field">
          <label for="files-import-url">نشانی HTTPS فایل</label>
          <input
            id="files-import-url"
            class="input"
            dir="ltr"
            type="url"
            placeholder="https://example.com/file.zip"
            value=${importUrl}
            disabled=${!!busy}
            onInput=${(event) => setImportUrl(event.currentTarget.value)}
          />
          <span class="hint">فقط میزبان‌های مجاز پشتیبانی می‌شوند.</span>
        </div>
        <div class="field">
          <label for="files-import-path">
            مسیر مقصد (اختیاری؛ نسبت به پوشهٔ جاری)
          </label>
          <input
            id="files-import-path"
            class="input"
            dir="ltr"
            placeholder="مثلاً downloads/file.zip"
            value=${importPath}
            disabled=${!!busy}
            onInput=${(event) => setImportPath(event.currentTarget.value)}
          />
        </div>
        <button
          type="button"
          class="btn btn-primary"
          disabled=${!!busy}
          onClick=${importFile}
        >
          ${busy === "import" ? "در حال دریافت…" : "دریافت فایل"}
        </button>
      </section>

      ${confirmDialog.pending
        ? html`<${ConfirmDialog}
            message=${confirmDialog.pending}
            onDecide=${confirmDialog.decide}
          />`
        : null}
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* App shell                                                           */
/* ------------------------------------------------------------------ */

const TABS = [
  ["chat", "💬", "چت"],
  ["store", "🛍️", "فروشگاه"],
  ["files", "📁", "فایل‌ها"],
  ["plugins", "🧩", "افزونه‌ها"],
  ["packages", "📦", "بسته‌ها"],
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
        ${page === "files" ? html`<${FilesPage} />` : null}
        ${page === "plugins" ? html`<${PluginsPage} />` : null}
        ${page === "packages" ? html`<${PackagesPage} />` : null}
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
