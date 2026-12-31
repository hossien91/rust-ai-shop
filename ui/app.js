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
const SESSIONS_KEY = "aishop.sessions.v1";
const SKILLS_KEY = "aishop.skills.v1";
const ACTIVE_SESSIONS_KEY = "aishop.activeSessions.v1";
const SESSION_TITLE = "نشست جدید";

const AGENT_MODES = {
  chat: {
    label: "چت",
    greeting: "سلام! در بخش چت چه کمکی می‌توانم بکنم؟",
    placeholder: "پیام خود را در بخش چت بنویسید…",
  },
  assistant: {
    label: "دستیار",
    greeting: "سلام! من دستیار فروشگاه هستم. چه کاری برایتان انجام دهم؟",
    placeholder: "چه کاری برای فروشگاه انجام دهم؟",
  },
};

// Both tabs run through the same chat endpoint (`/v1/chat/completions`); the
// only difference is the greeting and which skill set is injected as the
// system message. A skill belongs to exactly one of "chat" or "assistant".
const CHAT_BASE_PROMPT =
  "شما دستیار هوشمند فروشگاه هستید. پاسخ‌ها را دقیق، مفید و به زبان کاربر بنویسید.";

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

async function callTool(tool, input, plugin, approval, signal) {
  const body = { tool, input: input === undefined ? {} : input };
  if (plugin) body.plugin = plugin;
  if (approval) body.approval = approval;
  return api("/call", { method: "POST", body, signal });
}

// The chat becomes an agent conversation only while the `agent` plugin is
// loaded. Fetching `/plugins` per send keeps enable/disable/install changes
// effective without a UI reload; any failure falls back to plain chat.
async function agentPluginReady() {
  try {
    const data = await api("/plugins");
    const body = (data && data.result) || data || {};
    const plugins = Array.isArray(body)
      ? body
      : Array.isArray(body.plugins)
        ? body.plugins
        : [];
    return plugins.some(
      (plugin) =>
        plugin &&
        plugin.id === "agent" &&
        plugin.enabled !== false &&
        (!plugin.status || plugin.status === "loaded"),
    );
  } catch (_) {
    return false;
  }
}

function pluginToolNames(calls) {
  return (Array.isArray(calls) ? calls : [])
    .map((call) => {
      if (typeof call === "string") return call;
      if (!call || typeof call !== "object") return "";
      if (call.function && typeof call.function.name === "string") {
        return call.function.name;
      }
      return typeof call.name === "string" ? call.name : "";
    })
    .filter(Boolean);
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

function deleteSecret(name) {
  if (
    !window.android ||
    typeof window.android.secretDelete !== "function"
  ) {
    throw new Error(
      "حذف کلید در این نسخهٔ اپ پشتیبانی نمی‌شود؛ لطفاً اپلیکیشن را به‌روزرسانی کنید.",
    );
  }
  const ok = window.android.secretDelete(name);
  if (!ok) throw new Error("حذف کلید از Keystore ناموفق بود.");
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
/* Icons and local state helpers                                       */
/* ------------------------------------------------------------------ */

const ICONS = {
  menu: '<path d="M4 7h16M4 12h16M4 17h16"/>',
  more:
    '<circle cx="12" cy="5" r="1.7" fill="currentColor" stroke="none"/>' +
    '<circle cx="12" cy="12" r="1.7" fill="currentColor" stroke="none"/>' +
    '<circle cx="12" cy="19" r="1.7" fill="currentColor" stroke="none"/>',
  close: '<path d="M6 6l12 12M18 6L6 18"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  check: '<path d="M5 13l4 4L19 7"/>',
  copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/>',
  send: '<path d="M21 3L10 14M21 3l-7 18-4-7-7-4 18-7z"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor" stroke="none"/>',
  paperclip:
    '<path d="M21 11.5l-8.8 8.8a5 5 0 0 1-7.1-7.1l9.2-9.2a3.3 3.3 0 0 1 4.7 4.7l-9.2 9.2a1.7 1.7 0 0 1-2.4-2.4l8.5-8.5"/>',
  image:
    '<rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="8.5" cy="9.5" r="1.5"/><path d="M21 15l-5-5L5 20"/>',
  shield:
    '<path d="M12 3l7 3v6c0 4.5-3 7.5-7 9-4-1.5-7-4.5-7-9V6l7-3z"/><path d="M9 12l2 2 4-4"/>',
  activity: '<path d="M3 12h4l2.5-7 4 14 2.5-7h5"/>',
  pencil: '<path d="M4 20h4L19 9l-4-4L4 16v4z"/><path d="M14 6l4 4"/>',
  trash:
    '<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6"/>',
  "chevron-down": '<path d="M6 9l6 6 6-6"/>',
  "chevron-left": '<path d="M15 6l-6 6 6 6"/>',
  chat: '<path d="M21 12a8 8 0 0 1-8 8H5l-2 2V12a8 8 0 0 1 8-8h2a8 8 0 0 1 8 8z"/>',
  store:
    '<path d="M4 9l1.5-5h13L20 9M5 9v11h14V9M9 20v-6h6v6"/><path d="M4 9h16"/>',
  assistant:
    '<path d="M12 3v3M7 6h10a3 3 0 0 1 3 3v6a3 3 0 0 1-3 3H7a3 3 0 0 1-3-3V9a3 3 0 0 1 3-3z"/><path d="M9 11h.01M15 11h.01M9 15h6"/>',
  server:
    '<rect x="4" y="5" width="16" height="6" rx="1.5"/><rect x="4" y="13" width="16" height="6" rx="1.5"/><path d="M8 8h.01M8 16h.01"/>',
  plugins:
    '<path d="M10 3a2 2 0 0 1 4 0v2h3a1 1 0 0 1 1 1v3h2a2 2 0 0 1 0 4h-2v3a1 1 0 0 1-1 1h-3v-2a2 2 0 0 0-4 0v2H6a1 1 0 0 1-1-1v-3H3a2 2 0 0 1 0-4h2V6a1 1 0 0 1 1-1h4V3z"/>',
  skills:
    '<path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8L12 3z"/><path d="M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8L19 15z"/>',
  mcp:
    '<path d="M9 2v6M15 2v6M6 8h12v4a6 6 0 0 1-12 0V8z"/><path d="M12 18v4"/>',
  settings:
    '<path d="M4 6h16M4 12h16M4 18h16M8 4v4M16 10v4M8 16v4"/>',
  package:
    '<path d="M21 8l-9-5-9 5 9 5 9-5zM3 8v8l9 5 9-5V8M12 13v8"/>',
  folder:
    '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/>',
  file: '<path d="M6 3h8l4 4v14H6zM14 3v4h4"/>',
  sessions:
    '<path d="M8 6h12M8 12h12M8 18h12"/><path d="M4 6h.01M4 12h.01M4 18h.01"/>',
};

function Icon({ name, size = 20, className = "" }) {
  return html`<svg
    class=${"icon" + (className ? " " + className : "")}
    width=${size}
    height=${size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.8"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    dangerouslySetInnerHTML=${{ __html: ICONS[name] || "" }}
  ></svg>`;
}

function uniqueId(prefix) {
  const random =
    typeof crypto !== "undefined" &&
    typeof crypto.randomUUID === "function"
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10);
  return prefix + "-" + Date.now().toString(36) + "-" + random;
}

function readStoredJson(key, fallback) {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    const value = JSON.parse(raw);
    return value === null || value === undefined ? fallback : value;
  } catch (_) {
    return fallback;
  }
}

function writeStoredJson(key, value) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch (_) {
    /* storage may be full or unavailable; the in-memory state still works */
  }
}

function makeDefaultSession(mode) {
  return {
    id: uniqueId("session"),
    mode,
    title: SESSION_TITLE,
    messages: [],
    updatedAt: Date.now(),
  };
}

function normalizeUsage(raw) {
  if (!raw || typeof raw !== "object") return null;
  const prompt = Number(raw.prompt_tokens);
  const completion = Number(raw.completion_tokens);
  const total = Number(raw.total_tokens);
  if (![prompt, completion, total].some(Number.isFinite)) return null;
  const promptTokens = Number.isFinite(prompt) ? Math.max(0, prompt) : 0;
  const completionTokens = Number.isFinite(completion)
    ? Math.max(0, completion)
    : 0;
  const details =
    raw.prompt_tokens_details && typeof raw.prompt_tokens_details === "object"
      ? raw.prompt_tokens_details
      : null;
  const cachedRaw = details
    ? Number(details.cached_tokens)
    : Number(raw.cached_tokens);
  const cachedTokens = Number.isFinite(cachedRaw)
    ? Math.min(promptTokens, Math.max(0, cachedRaw))
    : 0;
  return {
    prompt_tokens: promptTokens,
    completion_tokens: completionTokens,
    total_tokens: Number.isFinite(total)
      ? Math.max(0, total)
      : promptTokens + completionTokens,
    cached_tokens: cachedTokens,
  };
}

function normalizeAttachment(raw) {
  if (!raw || typeof raw !== "object") return null;
  const name = typeof raw.name === "string" ? raw.name.trim() : "";
  if (!name) return null;
  const id =
    typeof raw.id === "string" && raw.id.trim() ? raw.id : uniqueId("att");
  if (raw.kind === "image") {
    if (
      typeof raw.dataUrl !== "string" ||
      !raw.dataUrl.startsWith("data:image/")
    ) {
      return null;
    }
    return { id, kind: "image", name, dataUrl: raw.dataUrl };
  }
  if (typeof raw.content !== "string") return null;
  return { id, kind: "file", name, content: raw.content };
}

function normalizeMessage(raw) {
  if (!raw || typeof raw !== "object") return null;
  if (raw.role !== "user" && raw.role !== "assistant") return null;
  const message = {
    role: raw.role,
    content: String(raw.content == null ? "" : raw.content),
  };
  if (Array.isArray(raw.calls)) message.calls = raw.calls;
  if (raw.meta) message.meta = String(raw.meta);
  if (raw.error) message.error = true;
  const usage = normalizeUsage(raw.usage);
  if (usage) message.usage = usage;
  const attachments = Array.isArray(raw.attachments)
    ? raw.attachments.map(normalizeAttachment).filter(Boolean)
    : [];
  if (attachments.length > 0) message.attachments = attachments;
  return message;
}

function normalizeSession(raw) {
  if (!raw || typeof raw !== "object") return null;
  if (typeof raw.id !== "string" || !raw.id.trim()) return null;
  const mode = raw.mode === "assistant" ? "assistant" : "chat";
  const messages = Array.isArray(raw.messages)
    ? raw.messages.map(normalizeMessage).filter(Boolean)
    : [];
  return {
    id: raw.id,
    mode,
    title:
      typeof raw.title === "string" && raw.title.trim()
        ? raw.title.trim()
        : SESSION_TITLE,
    messages,
    updatedAt: Number(raw.updatedAt) || Date.now(),
  };
}

function loadSessions() {
  const stored = readStoredJson(SESSIONS_KEY, []);
  const sessions = Array.isArray(stored)
    ? stored.map(normalizeSession).filter(Boolean)
    : [];
  for (const mode of ["chat", "assistant"]) {
    if (!sessions.some((session) => session.mode === mode)) {
      sessions.push(makeDefaultSession(mode));
    }
  }
  return sessions;
}

function loadActiveSessions() {
  const stored = readStoredJson(ACTIVE_SESSIONS_KEY, {});
  const active = { chat: "", assistant: "" };
  for (const mode of ["chat", "assistant"]) {
    if (stored && typeof stored[mode] === "string") active[mode] = stored[mode];
  }
  return active;
}

function loadSkills() {
  const stored = readStoredJson(SKILLS_KEY, []);
  if (!Array.isArray(stored)) return [];
  return stored
    .map((raw) => {
      if (
        !raw ||
        typeof raw !== "object" ||
        typeof raw.id !== "string" ||
        !raw.id.trim()
      ) {
        return null;
      }
      const name = typeof raw.name === "string" ? raw.name.trim() : "";
      const content = typeof raw.content === "string" ? raw.content : "";
      if (!name || !content.trim()) return null;
      return {
        id: raw.id,
        scope: raw.scope === "assistant" ? "assistant" : "chat",
        name,
        content,
        enabled: raw.enabled !== false,
        updatedAt: Number(raw.updatedAt) || Date.now(),
      };
    })
    .filter(Boolean);
}

function buildChatSkillPrompt(mode, skills) {
  const config = AGENT_MODES[mode] || AGENT_MODES.chat;
  const active = (Array.isArray(skills) ? skills : []).filter(
    (skill) =>
      skill &&
      skill.enabled !== false &&
      skill.scope === mode &&
      String(skill.name || "").trim() &&
      String(skill.content || "").trim(),
  );
  if (active.length === 0) return "";
  return (
    "\n\nمهارت‌های فعال بخش «" +
    config.label +
    "» (فقط در همین بخش استفاده شوند):\n\n" +
    active
      .map(
        (skill) =>
          "### " +
          String(skill.name).trim() +
          "\n" +
          String(skill.content).trim(),
      )
      .join("\n\n")
  );
}

function buildChatSystemPrompt(mode, skills) {
  return CHAT_BASE_PROMPT + buildChatSkillPrompt(mode, skills);
}

// The provider plugin accepts one text string per message, so attachments are
// folded into the user message before the request leaves the UI.
function messageForRequest(message) {
  const content = typeof message.content === "string" ? message.content : "";
  const attachments = Array.isArray(message.attachments)
    ? message.attachments
    : [];
  if (attachments.length === 0) {
    return { role: message.role, content };
  }
  const parts = [];
  if (content.trim()) parts.push(content.trim());
  for (const attachment of attachments) {
    if (attachment.kind === "file") {
      parts.push(
        "[محتوای فایل پیوست «" +
          attachment.name +
          "»]\n" +
          String(attachment.content == null ? "" : attachment.content),
      );
    } else if (attachment.kind === "image") {
      parts.push(
        "[تصویر پیوست «" +
          attachment.name +
          "» — مدل متنی فعلی محتوای تصویر را نمی‌بیند.]",
      );
    }
  }
  return { role: message.role, content: parts.join("\n\n") };
}

async function copyText(text) {
  try {
    if (
      typeof navigator !== "undefined" &&
      navigator.clipboard &&
      typeof navigator.clipboard.writeText === "function"
    ) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (_) {
    /* fall back to the selection based copy below */
  }
  let area = null;
  try {
    area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.top = "-1000px";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand("copy");
    if (area.parentNode) area.parentNode.removeChild(area);
    return ok;
  } catch (_) {
    if (area && area.parentNode) area.parentNode.removeChild(area);
    return false;
  }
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

function ChatPage({
  mode,
  session,
  hidden,
  skills,
  model,
  models,
  onModel,
  onMessagesChange,
}) {
  const config = AGENT_MODES[mode] || AGENT_MODES.chat;
  const messages =
    (session && Array.isArray(session.messages) && session.messages) || [];
  const [input, setInput] = useState("");
  const [attachments, setAttachments] = useState([]);
  const [openMenu, setOpenMenu] = useState("");
  const [access, setAccess] = useState("ask");
  const [accessBusy, setAccessBusy] = useState("");
  const [accessError, setAccessError] = useState("");
  const [copiedKey, setCopiedKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const logRef = useRef(null);
  const toolbarRef = useRef(null);
  const fileInputRef = useRef(null);
  const imageInputRef = useRef(null);
  const abortRef = useRef(null);
  const copyTimerRef = useRef(null);
  const sessionId = session && session.id;

  useEffect(() => {
    // The pane stays mounted across session switches so an in-flight model
    // request keeps running and still lands in its own session; only the
    // per-composer state resets for the newly shown session.
    setInput("");
    setAttachments([]);
    setOpenMenu("");
    setError("");
    setCopiedKey("");
  }, [sessionId]);

  useEffect(() => {
    if (logRef.current) {
      logRef.current.scrollTop = logRef.current.scrollHeight;
    }
  }, [messages, busy]);

  useEffect(
    () => () => {
      if (abortRef.current) {
        abortRef.current.abort();
        abortRef.current = null;
      }
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    },
    [],
  );

  useEffect(() => {
    if (!openMenu) return undefined;
    const onPointerDown = (event) => {
      if (toolbarRef.current && !toolbarRef.current.contains(event.target)) {
        setOpenMenu("");
      }
    };
    const onKeyDown = (event) => {
      if (event.key === "Escape") setOpenMenu("");
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [openMenu]);

  useEffect(() => {
    if (openMenu !== "access") return undefined;
    let cancelled = false;
    setAccessError("");
    api("/access")
      .then((data) => {
        if (cancelled) return;
        setAccess((data && data.result && data.result.mode) || "ask");
      })
      .catch((caught) => {
        if (!cancelled) setAccessError(errorMessage(caught));
      });
    return () => {
      cancelled = true;
    };
  }, [openMenu]);

  const stop = () => {
    if (abortRef.current) {
      abortRef.current.abort();
      abortRef.current = null;
    }
    setBusy(false);
  };

  const toggleMenu = (name) => {
    setOpenMenu((current) => (current === name ? "" : name));
  };

  const pickFile = () => {
    setOpenMenu("");
    if (fileInputRef.current) {
      fileInputRef.current.value = "";
      fileInputRef.current.click();
    }
  };

  const pickImage = () => {
    setOpenMenu("");
    if (imageInputRef.current) {
      imageInputRef.current.value = "";
      imageInputRef.current.click();
    }
  };

  const handleFilePick = async (event) => {
    const file = event.target.files && event.target.files[0];
    event.target.value = "";
    if (!file) return;
    setError("");
    if (file.size > 512 * 1024) {
      setError("حجم فایل متنی باید کمتر از ۵۱۲ کیلوبایت باشد.");
      return;
    }
    try {
      const content = await file.text();
      setAttachments((current) => [
        ...current,
        {
          id: uniqueId("att"),
          kind: "file",
          name: file.name || "فایل",
          content: content.slice(0, 80000),
        },
      ]);
    } catch (_) {
      setError("خواندن فایل ممکن نشد.");
    }
  };

  const handleImagePick = (event) => {
    const file = event.target.files && event.target.files[0];
    event.target.value = "";
    if (!file) return;
    setError("");
    if (file.size > 2 * 1024 * 1024) {
      setError("حجم عکس باید کمتر از ۲ مگابایت باشد.");
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result !== "string") return;
      setAttachments((current) => [
        ...current,
        {
          id: uniqueId("att"),
          kind: "image",
          name: file.name || "عکس",
          dataUrl: reader.result,
        },
      ]);
    };
    reader.onerror = () => setError("خواندن عکس ممکن نشد.");
    reader.readAsDataURL(file);
  };

  const removeAttachment = (id) => {
    setAttachments((current) =>
      current.filter((attachment) => attachment.id !== id),
    );
  };

  const changeAccess = async (mode) => {
    setAccessBusy(mode);
    setAccessError("");
    try {
      const data = await api("/access", { method: "PUT", body: { mode } });
      setAccess((data && data.result && data.result.mode) || mode);
      setOpenMenu("");
    } catch (caught) {
      setAccessError(errorMessage(caught));
    } finally {
      setAccessBusy("");
    }
  };

  const copyMessage = async (key, text) => {
    const ok = await copyText(String(text == null ? "" : text));
    if (!ok) {
      setError("کپی متن ممکن نشد.");
      return;
    }
    setCopiedKey(String(key));
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    copyTimerRef.current = setTimeout(() => {
      setCopiedKey("");
      copyTimerRef.current = null;
    }, 1400);
  };

  const send = async (event) => {
    if (event) event.preventDefault();
    const text = input.trim();
    const pendingAttachments = attachments;
    if (
      (!text && pendingAttachments.length === 0) ||
      busy ||
      !session
    ) {
      return;
    }
    const userMessage = { role: "user", content: text };
    if (pendingAttachments.length > 0) {
      userMessage.attachments = pendingAttachments;
    }
    const next = [...messages, userMessage];
    onMessagesChange(session.id, next);
    setInput("");
    setAttachments([]);
    setOpenMenu("");
    setBusy(true);
    setError("");
    const controller = new AbortController();
    abortRef.current = controller;
    let usingAgent = false;
    try {
      const agentReady = await agentPluginReady();
      if (controller.signal.aborted) return;
      let content = "";
      let calls = [];
      let meta = "";
      let usage = null;
      if (agentReady) {
        // When the agent plugin is loaded, the chat runs a real agent turn
        // through `POST /call` so the model sees the tool catalog and the
        // host executes its tool calls. The agent persists the session in kv.
        usingAgent = true;
        const task =
          messageForRequest(userMessage).content +
          buildChatSkillPrompt(mode, skills);
        const response = await callTool(
          "agent.run",
          {
            task,
            session_id: "ui:" + session.id,
            max_steps: 8,
            ...(model ? { model } : {}),
          },
          "agent",
          undefined,
          controller.signal,
        );
        if (response && response.requires_approval) {
          throw new Error(
            "agent.run نیاز به تأیید دارد و از چت پشتیبانی نمی‌شود.",
          );
        }
        const result =
          response &&
          Object.prototype.hasOwnProperty.call(response, "result")
            ? response.result
            : response;
        const answer = result && result.answer;
        content =
          typeof answer === "string"
            ? answer
            : answer == null
              ? ""
              : typeof answer === "object"
                ? JSON.stringify(answer)
                : String(answer);
        const steps = Array.isArray(result && result.steps)
          ? result.steps
          : [];
        calls = [];
        for (const step of steps) {
          const stepCalls =
            step && Array.isArray(step.tool_calls) ? step.tool_calls : [];
          for (const call of stepCalls) {
            if (call && typeof call.name === "string") calls.push(call.name);
          }
        }
        meta =
          "ایجنت: " +
          (calls.length > 0
            ? faNumber(calls.length) + " ابزار"
            : "پاسخ بدون ابزار");
        if (result && result.stopped === "max_steps") {
          content += "\n\n[ایجنت به سقف گام‌ها رسید.]";
        }
      } else {
        const history = next
          .filter((message) => !message.error)
          .map(messageForRequest);
        const payload = {
          model,
          messages: [
            {
              role: "system",
              content: buildChatSystemPrompt(mode, skills),
            },
            ...history,
          ],
        };
        const data = await api("/v1/chat/completions", {
          method: "POST",
          body: payload,
          signal: controller.signal,
        });
        content =
          data && data.choices && data.choices[0] && data.choices[0].message
            ? data.choices[0].message.content
            : "";
        calls = Array.isArray(data && data.usage && data.usage.tool_calls)
          ? data.usage.tool_calls
          : [];
        meta = data && data.model ? "مدل: " + data.model : "";
        usage = normalizeUsage(data && data.usage);
      }
      const reply = {
        role: "assistant",
        content: String(content) || "(پاسخی برنگشت)",
        calls,
        meta,
      };
      if (usage) reply.usage = usage;
      onMessagesChange(session.id, [...next, reply]);
    } catch (caught) {
      if (caught && (caught.name === "AbortError" || caught.code === 20)) {
        return;
      }
      const message = errorMessage(caught);
      setError(message);
      onMessagesChange(session.id, [
        ...next,
        {
          role: "assistant",
          content:
            (usingAgent ? "خطا در اجرای ایجنت: " : "خطا در پاسخ مدل: ") +
            message,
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

  const usageStats = useMemo(() => {
    let prompt = 0;
    let output = 0;
    let cached = 0;
    let total = 0;
    let responses = 0;
    for (const message of messages) {
      if (message.role !== "assistant" || !message.usage) continue;
      const messagePrompt = Math.max(
        0,
        Number(message.usage.prompt_tokens) || 0,
      );
      const messageOutput = Math.max(
        0,
        Number(message.usage.completion_tokens) || 0,
      );
      const messageCached = Math.min(
        messagePrompt,
        Math.max(0, Number(message.usage.cached_tokens) || 0),
      );
      prompt += messagePrompt;
      output += messageOutput;
      cached += messageCached;
      total += Math.max(
        0,
        Number(message.usage.total_tokens) || messagePrompt + messageOutput,
      );
      responses += 1;
    }
    return {
      total,
      responses,
      cacheHit: prompt > 0 ? Math.round((cached / prompt) * 100) : 0,
      uncached: Math.max(0, prompt - cached),
      cached,
      output,
    };
  }, [messages]);

  const canSend = (input.trim() !== "" || attachments.length > 0) && !busy;
  const activeAccess =
    ACCESS_MODES.find(([modeName]) => modeName === access) || ACCESS_MODES[0];
  const copyLabel = (key, label) =>
    copiedKey === String(key) ? "کپی شد" : label || "کپی متن";

  return html`
    <section class="card chat-card" hidden=${!!hidden}>
      <div class="chat-log" ref=${logRef}>
        <div class="bubble-wrap assistant">
          <div class="bubble assistant">
            <div class="bubble-text">${config.greeting}</div>
            <div class="bubble-tools">
              <button
                type="button"
                class=${"copy-btn" + (copiedKey === "greeting" ? " copied" : "")}
                aria-label=${copyLabel("greeting", "کپی سلام")}
                title=${copyLabel("greeting", "کپی")}
                onClick=${() => copyMessage("greeting", config.greeting)}
              >
                <${Icon}
                  name=${copiedKey === "greeting" ? "check" : "copy"}
                  size=${11}
                />
              </button>
            </div>
          </div>
        </div>
        ${messages.map(
          (message, index) => html`
            <div
              key=${index}
              class=${"bubble-wrap " + (message.role === "user" ? "user" : "assistant")}
            >
              <div
                class=${"bubble " +
                (message.role === "user" ? "user" : "assistant") +
                (message.error ? " error" : "")}
              >
                <div class="bubble-text">${message.content}</div>
                ${Array.isArray(message.attachments) &&
                message.attachments.length > 0
                  ? html`<div class="bubble-attachments">
                      ${message.attachments.map((attachment) =>
                        attachment.kind === "image"
                          ? html`<img
                              key=${attachment.id}
                              class="bubble-image"
                              src=${attachment.dataUrl}
                              alt=${attachment.name}
                              title=${attachment.name}
                            />`
                          : html`<span key=${attachment.id} class="bubble-attachment">
                              <${Icon} name="file" size=${12} />
                              <span dir="auto">${attachment.name}</span>
                            </span>`,
                      )}
                    </div>`
                  : null}
                ${message.calls && message.calls.length > 0
                  ? html`<span class="bubble-meta">
                      اجرای ابزار: ${faNumber(message.calls.length)}
                    </span>`
                  : null}
                ${pluginToolNames(message.calls).length > 0
                  ? html`<span class="bubble-meta" dir="ltr">
                      ${pluginToolNames(message.calls).join(" · ")}
                    </span>`
                  : null}
                ${message.meta
                  ? html`<span class="bubble-meta" dir="ltr">${message.meta}</span>`
                  : null}
                <div class="bubble-tools">
                  <button
                    type="button"
                    class=${"copy-btn" + (copiedKey === String(index) ? " copied" : "")}
                    aria-label=${copyLabel(index, "کپی متن")}
                    title=${copyLabel(index, "کپی")}
                    onClick=${() => copyMessage(index, message.content)}
                  >
                    <${Icon}
                      name=${copiedKey === String(index) ? "check" : "copy"}
                      size=${11}
                    />
                  </button>
                </div>
              </div>
            </div>
          `,
        )}
        ${busy
          ? html`<div class="bubble-wrap assistant">
              <div class="bubble assistant typing">در حال نوشتن…</div>
            </div>`
          : null}
      </div>

      ${error
        ? html`<div class="error-box chat-error">${error}</div>`
        : null}

      <form class="composer" onSubmit=${send}>
        ${attachments.length > 0
          ? html`<div class="composer-attachments">
              ${attachments.map((attachment) => html`
                <span class="attachment-chip" key=${attachment.id}>
                  ${attachment.kind === "image"
                    ? html`<img
                        class="attachment-thumb"
                        src=${attachment.dataUrl}
                        alt=${attachment.name}
                      />`
                    : html`<${Icon} name="file" size=${14} />`}
                  <span class="attachment-name" dir="auto">${attachment.name}</span>
                  <button
                    type="button"
                    class="attachment-remove"
                    aria-label=${"حذف " + attachment.name}
                    title="حذف"
                    onClick=${() => removeAttachment(attachment.id)}
                  >
                    <${Icon} name="close" size=${12} />
                  </button>
                </span>
              `)}
            </div>`
          : null}

        <div class="composer-input-row">
          <textarea
            class="textarea composer-input"
            rows="1"
            placeholder=${config.placeholder}
            value=${input}
            onInput=${(event) => {
              setInput(event.currentTarget.value);
              event.currentTarget.style.height = "auto";
              event.currentTarget.style.height =
                Math.min(event.currentTarget.scrollHeight, 132) + "px";
            }}
            onKeyDown=${(event) => {
              if (
                event.key === "Enter" &&
                (event.ctrlKey || event.metaKey) &&
                !event.shiftKey
              ) {
                event.preventDefault();
                if (canSend) send(event);
              }
            }}
          ></textarea>
          ${busy
            ? html`<button
                type="button"
                class="send-btn stop"
                aria-label="توقف"
                title="توقف"
                onClick=${stop}
              >
                <${Icon} name="stop" size=${16} />
              </button>`
            : html`<button
                type="submit"
                class="send-btn"
                aria-label="ارسال"
                title="ارسال"
                disabled=${!canSend}
              >
                <${Icon} name="send" size=${18} />
              </button>`}
        </div>

        <div class="composer-tools" ref=${toolbarRef}>
          <div class="composer-tool-wrap">
            <button
              type="button"
              class=${"composer-tool" + (openMenu === "attach" ? " active" : "")}
              title="پیوست فایل یا عکس"
              aria-label="پیوست فایل یا عکس"
              aria-haspopup="menu"
              aria-expanded=${openMenu === "attach" ? "true" : "false"}
              onClick=${() => toggleMenu("attach")}
            >
              <${Icon} name="paperclip" size=${16} />
            </button>
            ${openMenu === "attach"
              ? html`<div class="composer-popover" role="menu">
                  <div class="popover-title">پیوست</div>
                  <button
                    type="button"
                    class="popover-item"
                    role="menuitem"
                    onClick=${pickFile}
                  >
                    <${Icon} name="file" size=${15} />
                    <span>فایل متنی</span>
                  </button>
                  <button
                    type="button"
                    class="popover-item"
                    role="menuitem"
                    onClick=${pickImage}
                  >
                    <${Icon} name="image" size=${15} />
                    <span>عکس</span>
                  </button>
                  <p class="popover-hint">
                    فایل متنی داخل پیام قرار می‌گیرد. عکس فقط در همین گفتگو
                    نمایش داده می‌شود؛ مدل متنی فعلی محتوای تصویر را نمی‌بیند.
                  </p>
                </div>`
              : null}
          </div>

          <div class="composer-tool-wrap">
            <button
              type="button"
              class=${"composer-tool" + (openMenu === "access" ? " active" : "")}
              title="سطح دسترسی"
              aria-label="سطح دسترسی"
              aria-haspopup="menu"
              aria-expanded=${openMenu === "access" ? "true" : "false"}
              onClick=${() => toggleMenu("access")}
            >
              <${Icon} name="shield" size=${16} />
            </button>
            ${openMenu === "access"
              ? html`<div class="composer-popover" role="menu">
                  <div class="popover-title">سطح دسترسی</div>
                  ${accessError
                    ? html`<div class="popover-error">${accessError}</div>`
                    : null}
                  ${ACCESS_MODES.map(
                    ([modeName, label, hint]) => html`
                      <button
                        type="button"
                        key=${modeName}
                        class=${"popover-item popover-option" +
                        (access === modeName ? " selected" : "")}
                        role="menuitemradio"
                        aria-checked=${access === modeName ? "true" : "false"}
                        disabled=${!!accessBusy}
                        onClick=${() => changeAccess(modeName)}
                      >
                        <span class="popover-option-main">
                          <span>${label}</span>
                          ${access === modeName
                            ? html`<${Icon} name="check" size=${14} />`
                            : null}
                        </span>
                        <span class="popover-option-hint">${hint}</span>
                      </button>
                    `,
                  )}
                </div>`
              : null}
          </div>

          <div class="composer-tool-wrap">
            <button
              type="button"
              class=${"composer-tool" + (openMenu === "tokens" ? " active" : "")}
              title="مصرف توکن"
              aria-label="مصرف توکن"
              aria-haspopup="menu"
              aria-expanded=${openMenu === "tokens" ? "true" : "false"}
              onClick=${() => toggleMenu("tokens")}
            >
              <${Icon} name="activity" size=${16} />
            </button>
            ${openMenu === "tokens"
              ? html`<div
                  class="composer-popover popover-usage"
                  role="menu"
                >
                  <div class="popover-title">مصرف توکن این نشست</div>
                  ${usageStats.responses === 0
                    ? html`<p class="popover-hint">
                        هنوز پاسخی دریافت نشده است.
                      </p>`
                    : html`
                        <div class="usage-row">
                          <span>مصرف توکن :</span>
                          <b>${faNumber(usageStats.total)}</b>
                        </div>
                        <div class="usage-row">
                          <span>نرخ کش :</span>
                          <b>${faNumber(usageStats.cacheHit)}٪</b>
                        </div>
                        <div class="usage-row">
                          <span>ورودی بدون کش :</span>
                          <b>${faNumber(usageStats.uncached)}</b>
                        </div>
                        <div class="usage-row">
                          <span>ورودی کش‌شده :</span>
                          <b>${faNumber(usageStats.cached)}</b>
                        </div>
                        <div class="usage-row">
                          <span>خروجی :</span>
                          <b>${faNumber(usageStats.output)}</b>
                        </div>
                      `}
                </div>`
              : null}
          </div>

          <div class="composer-tool-wrap composer-model-wrap">
            <button
              type="button"
              class=${"composer-tool composer-model" + (openMenu === "model" ? " active" : "")}
              title="انتخاب مدل"
              aria-label="انتخاب مدل"
              aria-haspopup="menu"
              aria-expanded=${openMenu === "model" ? "true" : "false"}
              onClick=${() => toggleMenu("model")}
            >
              <span class="composer-model-name" dir="ltr">${model}</span>
              <${Icon} name="chevron-down" size=${13} />
            </button>
            ${openMenu === "model"
              ? html`<div class="composer-popover popover-models" role="menu">
                  <div class="popover-title">انتخاب مدل</div>
                  <div class="popover-list">
                    ${modelOptions.map(
                      (name) => html`
                        <button
                          type="button"
                          key=${name}
                          class=${"popover-item" +
                          (model === name ? " selected" : "")}
                          role="menuitemradio"
                          aria-checked=${model === name ? "true" : "false"}
                          onClick=${() => {
                            onModel(name);
                            setOpenMenu("");
                          }}
                        >
                          <span dir="ltr">${name}</span>
                          ${model === name
                            ? html`<${Icon} name="check" size=${14} />`
                            : null}
                        </button>
                      `,
                    )}
                  </div>
                </div>`
              : null}
          </div>
        </div>

        <input
          type="file"
          class="visually-hidden"
          ref=${fileInputRef}
          tabindex="-1"
          aria-hidden="true"
          accept=".txt,.md,.markdown,.json,.csv,.tsv,.log,.yaml,.yml,.xml,.html,.css,.js,.ts,.py,.rs,.toml,.sh,.sql"
          onChange=${handleFilePick}
        />
        <input
          type="file"
          class="visually-hidden"
          ref=${imageInputRef}
          tabindex="-1"
          aria-hidden="true"
          accept="image/*"
          onChange=${handleImagePick}
        />
      </form>
    </section>
  `;
}

/* ------------------------------------------------------------------ */
/* Skills                                                              */
/* ------------------------------------------------------------------ */

function SkillsPage({ skills, onAdd, onUpdate, onRemove }) {
  const [scope, setScope] = useState("chat");
  const [name, setName] = useState("");
  const [content, setContent] = useState("");
  const [editingId, setEditingId] = useState("");
  const [draftName, setDraftName] = useState("");
  const [draftContent, setDraftContent] = useState("");
  const confirmDialog = useConfirm();

  const list = (skills || []).filter((skill) => skill.scope === scope);
  const chatCount = (skills || []).filter((skill) => skill.scope === "chat").length;
  const assistantCount = (skills || []).filter(
    (skill) => skill.scope === "assistant",
  ).length;
  const config = AGENT_MODES[scope];

  const switchScope = (next) => {
    setScope(next);
    setEditingId("");
  };

  const submitNew = (event) => {
    event.preventDefault();
    const cleanName = name.trim();
    const cleanContent = content.trim();
    if (!cleanName || !cleanContent) return;
    onAdd(scope, cleanName, cleanContent);
    setName("");
    setContent("");
  };

  const beginEdit = (skill) => {
    setEditingId(skill.id);
    setDraftName(skill.name);
    setDraftContent(skill.content);
  };

  const saveEdit = () => {
    if (!editingId) return;
    const cleanName = draftName.trim();
    const cleanContent = draftContent.trim();
    if (!cleanName || !cleanContent) return;
    onUpdate(editingId, { name: cleanName, content: cleanContent });
    setEditingId("");
  };

  const removeSkill = async (skill) => {
    const approved = await confirmDialog.confirm(
      "اسکیل «" + skill.name + "» حذف شود؟",
    );
    if (!approved) return;
    if (editingId === skill.id) setEditingId("");
    onRemove(skill.id);
  };

  return html`
    <div class="stack">
      <section class="card stack">
        <h2>اسکیل‌ها</h2>
        <p class="muted small">
          اسکیل‌ها به‌صورت جداگانه به بخش‌های «چت» و «دستیار» تزریق می‌شوند؛
          هر بخش فقط اسکیل‌های فعال خودش را می‌بیند. متن اسکیل‌های فعال به‌عنوان
          دستور سیستمی به همان گفتگو اضافه می‌شود.
        </p>
        <div class="tabs" role="tablist" aria-label="بخش اسکیل‌ها">
          <button
            type="button"
            role="tab"
            class=${"tab" + (scope === "chat" ? " active" : "")}
            aria-selected=${scope === "chat" ? "true" : "false"}
            onClick=${() => switchScope("chat")}
          >
            اسکیل‌های چت (${faNumber(chatCount)})
          </button>
          <button
            type="button"
            role="tab"
            class=${"tab" + (scope === "assistant" ? " active" : "")}
            aria-selected=${scope === "assistant" ? "true" : "false"}
            onClick=${() => switchScope("assistant")}
          >
            اسکیل‌های دستیار (${faNumber(assistantCount)})
          </button>
        </div>
        <p class="muted small">
          اکنون در حال مدیریت اسکیل‌های بخش «${config.label}».
        </p>
      </section>

      <section class="card stack">
        <h2>اسکیل‌های بخش «${config.label}»</h2>
        ${list.length === 0
          ? html`<div class="empty">
              هنوز اسکیلی برای این بخش تعریف نشده است.
            </div>`
          : list.map(
              (skill) => html`
                <div class="skill-card" key=${skill.id}>
                  ${editingId === skill.id
                    ? html`
                        <div class="field">
                          <label for=${"skill-name-" + skill.id}>نام اسکیل</label>
                          <input
                            id=${"skill-name-" + skill.id}
                            class="input"
                            autocomplete="off"
                            value=${draftName}
                            onInput=${(event) =>
                              setDraftName(event.currentTarget.value)}
                          />
                        </div>
                        <div class="field">
                          <label for=${"skill-content-" + skill.id}>
                            متن اسکیل
                          </label>
                          <textarea
                            id=${"skill-content-" + skill.id}
                            class="textarea"
                            rows="5"
                            value=${draftContent}
                            onInput=${(event) =>
                              setDraftContent(event.currentTarget.value)}
                          ></textarea>
                        </div>
                        <div class="row">
                          <button
                            type="button"
                            class="btn btn-primary btn-small"
                            disabled=${!draftName.trim() || !draftContent.trim()}
                            onClick=${saveEdit}
                          >
                            <${Icon} name="check" size=${16} /> ذخیره
                          </button>
                          <button
                            type="button"
                            class="btn btn-ghost btn-small"
                            onClick=${() => setEditingId("")}
                          >
                            <${Icon} name="close" size=${16} /> لغو
                          </button>
                        </div>
                      `
                    : html`
                        <div class="row-between">
                          <label class="skill-toggle">
                            <input
                              type="checkbox"
                              checked=${skill.enabled !== false}
                              onChange=${(event) =>
                                onUpdate(skill.id, {
                                  enabled: event.currentTarget.checked,
                                })}
                            />
                            <span class="item-title">${skill.name}</span>
                            <span
                              class=${"badge " +
                              (skill.enabled !== false ? "ok" : "disabled")}
                            >
                              ${skill.enabled !== false ? "فعال" : "غیرفعال"}
                            </span>
                          </label>
                          <div class="row skill-actions">
                            <button
                              type="button"
                              class="mini-icon-btn"
                              aria-label=${"ویرایش " + skill.name}
                              title="ویرایش"
                              onClick=${() => beginEdit(skill)}
                            >
                              <${Icon} name="pencil" size=${17} />
                            </button>
                            <button
                              type="button"
                              class="mini-icon-btn danger"
                              aria-label=${"حذف " + skill.name}
                              title="حذف"
                              onClick=${() => removeSkill(skill)}
                            >
                              <${Icon} name="trash" size=${17} />
                            </button>
                          </div>
                        </div>
                        <p class="skill-content">${skill.content}</p>
                      `}
                </div>
              `,
            )}
      </section>

      <section class="card stack">
        <h2>افزودن اسکیل به بخش «${config.label}»</h2>
        <form class="stack" onSubmit=${submitNew}>
          <div class="field">
            <label for="skill-new-name">نام اسکیل</label>
            <input
              id="skill-new-name"
              class="input"
              autocomplete="off"
              placeholder="مثلاً لحن پاسخ‌ها"
              value=${name}
              onInput=${(event) => setName(event.currentTarget.value)}
            />
          </div>
          <div class="field">
            <label for="skill-new-content">متن اسکیل</label>
            <textarea
              id="skill-new-content"
              class="textarea"
              rows="5"
              placeholder="دستورالعمل یا نکته‌ای که مدل باید در این بخش رعایت کند…"
              value=${content}
              onInput=${(event) => setContent(event.currentTarget.value)}
            ></textarea>
            <span class="hint">
              فقط وقتی اسکیل فعال باشد و در همین بخش گفتگو کنید به مدل تزریق
              می‌شود.
            </span>
          </div>
          <button
            type="submit"
            class="btn btn-primary"
            disabled=${!name.trim() || !content.trim()}
          >
            <${Icon} name="plus" size=${17} /> افزودن اسکیل
          </button>
        </form>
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

function secretFieldName(field) {
  const label = String(field.label || field.key)
    .replace(/\s*\(اختیاری\)\s*/g, "")
    .trim();
  return label || field.key;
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

/* ------------------------------------------------------------------ */
/* Zen proxy model settings                                            */
/* ------------------------------------------------------------------ */

function zenModelIds(list) {
  return providerNormalizeModels(list).map((model) => model.id);
}

/*
 * The chat-picker model selection for the zenproxy plugin. "بارگذاری مدل‌ها"
 * fetches the complete live/baked catalog; the checkboxes choose which ids
 * `proxy.models` offers to the chat page. Custom ids can be added outside the
 * catalog, and the whole selection is stored in plugin KV by
 * `proxy.selection.set`.
 */
function ZenModelSettings({ plugin, enabled, onRefreshModels }) {
  const [catalog, setCatalog] = useState([]);
  const [catalogSource, setCatalogSource] = useState("");
  const [catalogLoaded, setCatalogLoaded] = useState(false);
  const [selected, setSelected] = useState([]);
  const [custom, setCustom] = useState([]);
  const [configured, setConfigured] = useState(false);
  const [customInput, setCustomInput] = useState("");
  const [busy, setBusy] = useState("selection");
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    let cancelled = false;
    setBusy("selection");
    callTool("proxy.selection.get", {}, plugin.id)
      .then((response) => {
        if (cancelled) return;
        const data = providerToolResult(response);
        if (!data || typeof data !== "object") return;
        setSelected(zenModelIds(data.selected));
        setCustom(zenModelIds(data.custom));
        setConfigured(Boolean(data.configured));
      })
      .catch((caught) => {
        if (!cancelled) {
          setError(
            "خواندن انتخاب فعلی مدل‌ها ناموفق بود: " + errorMessage(caught),
          );
        }
      })
      .finally(() => {
        if (!cancelled) setBusy("");
      });
    return () => {
      cancelled = true;
    };
  }, [plugin.id]);

  const rows = useMemo(() => {
    const seen = new Set();
    const result = [];
    for (const id of [...catalog, ...custom, ...selected]) {
      if (!id || seen.has(id)) continue;
      seen.add(id);
      result.push({
        id,
        custom: custom.includes(id),
        outsideCatalog: catalogLoaded && !catalog.includes(id),
      });
    }
    return result;
  }, [catalog, custom, selected, catalogLoaded]);

  const loadCatalog = async () => {
    if (busy || !enabled) return;
    setBusy("catalog");
    setError("");
    setNotice("");
    try {
      const data = providerToolResult(
        await callTool("proxy.catalog", {}, plugin.id),
      );
      const ids = zenModelIds(data && data.models);
      setCatalog(ids);
      setCatalogSource(
        data && typeof data.source === "string" ? data.source : "",
      );
      setCatalogLoaded(true);
      if (!configured) {
        setSelected((previous) => zenModelIds([...previous, ...ids]));
      }
      if (ids.length === 0) {
        setError("کاتالوگ هیچ مدلی برنگرداند.");
      } else {
        setNotice(
          configured
            ? "فهرست مدل‌ها بارگذاری شد؛ انتخاب‌های فعلی حفظ شدند."
            : "فهرست مدل‌ها بارگذاری شد؛ همه به‌طور پیش‌فرض انتخاب شده‌اند. هر مدلی را نمی‌خواهید تیکش را بردارید.",
        );
      }
    } catch (caught) {
      setError("بارگذاری مدل‌ها ناموفق بود: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const toggleModel = (id, checked) => {
    setError("");
    setNotice("");
    setSelected((previous) => {
      if (checked) {
        return previous.includes(id) ? previous : [...previous, id];
      }
      return previous.filter((item) => item !== id);
    });
  };

  const selectAll = () => {
    if (!enabled) return;
    setError("");
    setNotice("");
    setSelected(zenModelIds(rows.map((row) => row.id)));
  };

  const selectNone = () => {
    if (!enabled) return;
    setError("");
    setNotice("");
    setSelected([]);
  };

  const addCustom = () => {
    if (!enabled) return;
    setError("");
    setNotice("");
    const id = customInput.trim();
    if (!id) {
      setError("شناسهٔ مدل سفارشی را وارد کنید.");
      return;
    }
    if (/\s/.test(id)) {
      setError("شناسهٔ مدل نباید فاصله یا خط جدید داشته باشد.");
      return;
    }
    if (id.length > 200) {
      setError("شناسهٔ مدل بیش از ۲۰۰ نویسه است.");
      return;
    }
    if (rows.some((row) => row.id === id)) {
      setSelected((previous) =>
        previous.includes(id) ? previous : [...previous, id],
      );
      setCustomInput("");
      setNotice("مدل «" + id + "» از قبل در فهرست بود و انتخاب شد.");
      return;
    }
    setCustom((previous) => [...previous, id]);
    setSelected((previous) => [...previous, id]);
    setCustomInput("");
    setNotice(
      "مدل سفارشی «" +
        id +
        "» اضافه شد؛ برای اعمال، «ذخیرهٔ مدل‌ها» را بزنید.",
    );
  };

  const removeCustom = (id) => {
    if (!enabled) return;
    setError("");
    setNotice("");
    setCustom((previous) => previous.filter((item) => item !== id));
    if (!catalog.includes(id)) {
      setSelected((previous) => previous.filter((item) => item !== id));
    }
    setNotice(
      "مدل سفارشی «" + id + "» حذف شد؛ برای اعمال، «ذخیرهٔ مدل‌ها» را بزنید.",
    );
  };

  const saveSelection = async () => {
    if (busy || !enabled) return;
    setError("");
    setNotice("");
    const ordered = [];
    const seen = new Set();
    for (const row of rows) {
      if (selected.includes(row.id) && !seen.has(row.id)) {
        seen.add(row.id);
        ordered.push(row.id);
      }
    }
    for (const id of selected) {
      if (!seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
    if (ordered.length === 0) {
      setError("حداقل یک مدل برای نمایش در صفحهٔ چت انتخاب کنید.");
      return;
    }
    setBusy("save");
    try {
      const data =
        providerToolResult(
          await callTool(
            "proxy.selection.set",
            { selected: ordered, custom: zenModelIds(custom) },
            plugin.id,
          ),
        ) || {};
      setSelected(zenModelIds(data.selected));
      setCustom(zenModelIds(data.custom));
      setConfigured(true);
      setNotice("مدل‌های صفحهٔ چت ذخیره شد.");
      if (typeof onRefreshModels === "function") {
        await onRefreshModels();
      }
    } catch (caught) {
      setError("ذخیرهٔ مدل‌ها ناموفق بود: " + errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const anyBusy = Boolean(busy);

  return html`
    <section class="card stack" data-testid="zen-models">
      <div class="row-between">
        <h2>مدل‌های صفحهٔ چت</h2>
        <span class="badge">${faNumber(selected.length)} انتخاب‌شده</span>
      </div>
      <p class="muted">
        مدل‌هایی که اینجا تیک می‌خورند در فهرست انتخاب مدلِ صفحهٔ گفتگو
        نمایش داده می‌شوند. می‌توانید مدل دلخواهی را هم که در کاتالوگ نیست
        اضافه کنید.
      </p>
      ${!enabled
        ? html`<div class="warn-box">
            برای تغییر مدل‌ها ابتدا پلاگین Zen proxy را فعال کنید.
          </div>`
        : null}
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}
      <div class="row model-picker-toolbar">
        <button
          type="button"
          class="btn btn-primary"
          disabled=${!enabled || anyBusy}
          onClick=${loadCatalog}
        >
          ${busy === "catalog" ? "در حال بارگذاری…" : "بارگذاری مدل‌ها"}
        </button>
        ${catalogLoaded
          ? html`
              <button
                type="button"
                class="btn btn-small btn-ghost"
                disabled=${!enabled || anyBusy || rows.length === 0}
                onClick=${selectAll}
              >
                انتخاب همه
              </button>
              <button
                type="button"
                class="btn btn-small btn-ghost"
                disabled=${!enabled || anyBusy || selected.length === 0}
                onClick=${selectNone}
              >
                برداشتن همهٔ تیک‌ها
              </button>
            `
          : null}
      </div>
      ${busy === "selection"
        ? html`<p class="muted">در حال خواندن مدل‌های ذخیره‌شده…</p>`
        : rows.length > 0
          ? html`
              <div
                class="model-picker-list"
                role="group"
                aria-label="مدل‌های صفحهٔ چت"
              >
                ${rows.map(
                  (row) => html`
                    <div class="model-picker-row" key=${row.id}>
                      <label class="zen-model-toggle">
                        <input
                          type="checkbox"
                          checked=${selected.includes(row.id)}
                          disabled=${!enabled || anyBusy}
                          onChange=${(event) =>
                            toggleModel(row.id, event.currentTarget.checked)}
                        />
                        <span class="model-picker-id" dir="ltr">${row.id}</span>
                      </label>
                      ${row.custom ? html`<span class="badge">سفارشی</span>` : null}
                      ${!row.custom && row.outsideCatalog
                        ? html`<span class="badge">خارج از کاتالوگ</span>`
                        : null}
                      ${row.custom
                        ? html`
                            <button
                              type="button"
                              class="btn btn-small btn-ghost"
                              disabled=${!enabled || anyBusy}
                              onClick=${() => removeCustom(row.id)}
                              aria-label=${"حذف مدل سفارشی " + row.id}
                            >
                              حذف
                            </button>
                          `
                        : null}
                    </div>
                  `,
                )}
              </div>
              ${catalogLoaded
                ? html`<span class="hint">
                    منبع کاتالوگ:
                    ${catalogSource === "live"
                      ? "کاتالوگ زندهٔ Zen"
                      : "فهرست داخلی پلاگین (کاتالوگ زنده در دسترس نبود)"}
                  </span>`
                : html`<span class="hint">
                    برای دیدن همهٔ مدل‌های در دسترس، «بارگذاری مدل‌ها» را بزنید.
                  </span>`}
            `
          : html`<p class="muted">
              هنوز مدلی بارگذاری نشده است. روی «بارگذاری مدل‌ها» بزنید تا
              فهرست مدل‌های در دسترس با کادر انتخاب نمایش داده شود.
            </p>`}
      <div class="field zen-custom-field">
        <label for="zen-custom-model">
          افزودن مدل سفارشی (خارج از فهرست)
        </label>
        <div class="row zen-custom-row">
          <input
            id="zen-custom-model"
            class="input grow"
            dir="ltr"
            type="text"
            autocomplete="off"
            placeholder="subq-savant-1.4-free"
            value=${customInput}
            disabled=${!enabled || anyBusy}
            onInput=${(event) => setCustomInput(event.currentTarget.value)}
            onKeyDown=${(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                addCustom();
              }
            }}
          />
          <button
            type="button"
            class="btn btn-small"
            disabled=${!enabled || anyBusy || !customInput.trim()}
            onClick=${addCustom}
          >
            افزودن
          </button>
        </div>
        <span class="hint">
          شناسهٔ دقیق مدل را بدون فاصله وارد کنید؛ مثلاً
          <code dir="ltr">subq-savant-1.4-free</code>. مدل‌های سفارشی همان‌طور
          که نوشته‌اید در درخواست‌ها به Zen فرستاده می‌شوند.
        </span>
      </div>
      <div class="row">
        <button
          type="button"
          class="btn btn-primary"
          disabled=${!enabled || anyBusy}
          onClick=${saveSelection}
        >
          ${busy === "save" ? "در حال ذخیره…" : "ذخیرهٔ مدل‌ها"}
        </button>
        <span class="hint">
          ${configured
            ? "انتخاب ذخیره‌شده جایگزین فهرست کامل مدل‌های Zen در صفحهٔ چت می‌شود."
            : "تا وقتی انتخاب ذخیره نشود، همهٔ مدل‌های Zen نمایش داده می‌شوند."}
        </span>
      </div>
    </section>
  `;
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
function PluginDetail({
  plugin,
  confirm,
  onBack,
  onToggle,
  onRemove,
  onRefreshModels,
  providerMode = false,
}) {
  const fields = useMemo(() => pluginConfigFields(plugin), [plugin]);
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

  const clearSecret = async (field) => {
    const name = secretFieldName(field);
    const approved = await confirm(
      `مقدار «${name}» از Keystore حذف شود؟`,
    );
    if (!approved) return;
    setError("");
    setNotice("");
    try {
      deleteSecret(field.key);
      setValues((previous) => ({ ...previous, [field.key]: "" }));
      refreshPresence();
      setNotice("کلید حذف شد.");
    } catch (caught) {
      setError(errorMessage(caught));
    }
  };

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
      ${providerMode
        ? null
        : html`
            <div class="row-between">
              <button
                type="button"
                class="btn btn-ghost btn-small"
                onClick=${onBack}
              >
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
          `}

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
                        ? html`<div class="row">
                            <span class="hint">
                              ${presence[field.key]
                                ? "✓ در Keystore ذخیره شده است"
                                : "هنوز ذخیره نشده است"}
                            </span>
                            ${presence[field.key]
                              ? html`<button
                                  type="button"
                                  class="btn btn-small btn-danger"
                                  disabled=${saving}
                                  onClick=${() => clearSecret(field)}
                                >
                                  حذف ${secretFieldName(field)}
                                </button>`
                              : null}
                          </div>`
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

      ${plugin.id === "zenproxy"
        ? html`<${ZenModelSettings}
            plugin=${plugin}
            enabled=${loaded && plugin.enabled !== false}
            onRefreshModels=${onRefreshModels}
          />`
        : null}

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

function PluginsPage({ initialPluginId = "", onRefreshModels } = {}) {
  const [plugins, setPlugins] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [catalog, setCatalog] = useState(null);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogError, setCatalogError] = useState("");
  const [selectedId, setSelectedId] = useState(initialPluginId || "");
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
          onRefreshModels=${onRefreshModels}
          providerMode=${Boolean(initialPluginId)}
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
      ${initialPluginId &&
      !loading &&
      !plugins.some((plugin) => plugin.id === initialPluginId)
        ? html`<div class="warn-box">
            پلاگین «${initialPluginId}» پیدا نشد. از کاتالوگ زیر نصب یا فعالش
            کنید.
          </div>`
        : null}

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
/* Logs                                                                */
/* ------------------------------------------------------------------ */

function logsFormatTime(timestamp) {
  if (!timestamp) return "—";
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return String(timestamp);
  try {
    return date.toLocaleString("fa-IR", {
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch (_) {
    return date.toLocaleString();
  }
}

function logsLevel(level) {
  const value = String(level || "info").toLowerCase();
  if (value === "error") return { label: "خطا", tone: "failed" };
  if (value === "warn") return { label: "هشدار", tone: "disabled" };
  if (value === "debug" || value === "trace") return { label: value, tone: "" };
  return { label: "اطلاع", tone: "" };
}

function logsLine(entry) {
  const level = logsLevel(entry && entry.level);
  const timestamp = String((entry && entry.timestamp) || "");
  const message = String((entry && entry.message) || "");
  return [timestamp, "[" + level.label + "]", message]
    .filter((part) => part)
    .join(" ");
}

/*
 * The host log viewer: reads `GET /logs?limit=N` (the `tool-logs` plugin's
 * route over host.log.jsonl) and shows the newest events first. A missing
 * plugin or an unreadable log surfaces as an error box rather than an
 * empty page.
 */
function LogsPage() {
  const [entries, setEntries] = useState([]);
  const [limit, setLimit] = useState(100);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState("");
  const copiedTimer = useRef(null);

  const load = useCallback(async (count) => {
    setLoading(true);
    setError("");
    try {
      const data = await api("/logs?limit=" + encodeURIComponent(count));
      const result = (data && data.result) || {};
      const list = Array.isArray(result.entries)
        ? result.entries
        : Array.isArray(data && data.entries)
          ? data.entries
          : [];
      setEntries(list);
    } catch (caught) {
      setEntries([]);
      setError(
        "خواندن لاگ‌ها ناموفق بود: " +
          errorMessage(caught) +
          " — اگر پلاگین tool-logs نصب نیست، آن را از بسته‌ها نصب یا فعال کنید.",
      );
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load(limit);
  }, [load, limit]);

  useEffect(
    () => () => {
      if (copiedTimer.current) clearTimeout(copiedTimer.current);
    },
    [],
  );

  const copyLog = async (key, text) => {
    const ok = await copyText(text);
    if (!ok) {
      setError("کپی متن لاگ ممکن نشد.");
      return;
    }
    setCopied(key);
    if (copiedTimer.current) clearTimeout(copiedTimer.current);
    copiedTimer.current = setTimeout(() => {
      setCopied("");
      copiedTimer.current = null;
    }, 1500);
  };

  const ordered = [...entries].reverse();
  const copyLabel = (key, label) => (copied === key ? "کپی شد" : label);

  return html`
    <div class="stack" data-testid="logs-page">
      <section class="card stack">
        <div class="row-between">
          <h2>لاگ‌ها</h2>
          <div class="row">
            <select
              class="select"
              aria-label="تعداد لاگ‌ها"
              value=${String(limit)}
              onChange=${(event) =>
                setLimit(Number(event.currentTarget.value) || 100)}
            >
              ${[50, 100, 200, 500].map(
                (count) => html`
                  <option key=${count} value=${String(count)}>
                    ${faNumber(count)} مورد آخر
                  </option>
                `,
              )}
            </select>
            <button
              type="button"
              class="btn btn-small"
              disabled=${loading}
              onClick=${() => load(limit)}
            >
              ${loading ? "در حال خواندن…" : "به‌روزرسانی"}
            </button>
            <button
              type="button"
              class="btn btn-small"
              disabled=${loading || ordered.length === 0}
              onClick=${() => copyLog("all", ordered.map(logsLine).join("\n"))}
            >
              ${copyLabel("all", "کپی همه")}
            </button>
          </div>
        </div>
        <p class="muted small">
          آخرین رخدادهای ثبت‌شده در <code dir="ltr">host.log.jsonl</code> از
          مسیر <code dir="ltr">GET /logs</code>؛ تازه‌ترین مورد بالای فهرست
          است.
        </p>
        ${error ? html`<div class="error-box">${error}</div>` : null}
        ${!error && !loading && ordered.length === 0
          ? html`<div class="empty">هنوز لاگی ثبت نشده است.</div>`
          : null}
        ${!error && ordered.length > 0
          ? html`
              <div class="log-list" data-testid="log-entries">
                ${ordered.map((entry, index) => {
                  const level = logsLevel(entry.level);
                  return html`
                    <div class="log-row" key=${index}>
                      <div class="log-meta">
                        <span
                          class=${"badge" +
                          (level.tone ? " " + level.tone : "")}
                        >
                          ${level.label}
                        </span>
                        <span class="log-time" dir="ltr">
                          ${logsFormatTime(entry.timestamp)}
                        </span>
                        <button
                          type="button"
                          class=${"copy-btn log-copy" +
                          (copied === "row:" + index ? " copied" : "")}
                          aria-label=${copyLabel(
                            "row:" + index,
                            "کپی این لاگ",
                          )}
                          title=${copyLabel("row:" + index, "کپی")}
                          onClick=${() =>
                            copyLog("row:" + index, logsLine(entry))}
                        >
                          <${Icon}
                            name=${copied === "row:" + index ? "check" : "copy"}
                            size=${12}
                          />
                        </button>
                      </div>
                      <div class="log-message">
                        ${String(entry.message || "")}
                      </div>
                    </div>
                  `;
                })}
              </div>
            `
          : null}
      </section>
    </div>
  `;
}

/* ------------------------------------------------------------------ */
/* MCP page                                                            */
/* ------------------------------------------------------------------ */

/*
 * The MCP page manages the saved MCP servers, mirroring the Providers page:
 * a list of servers with add/edit/enable/disable/delete and per-server
 * connect/disconnect plus the tool list of connected servers. The plugin
 * keeps the profiles in its KV and the optional Authorization/Cookie values
 * in the Keystore; this page only mirrors them.
 */
function mcpSecretName(serverId, kind) {
  const safe = String(serverId || "mcp")
    .toLowerCase()
    .replace(/[^a-z0-9]/g, "_")
    .slice(0, 80);
  return "mcp_" + (safe || "mcp") + "_" + kind;
}

function McpServerModal({
  server,
  runTool,
  onClose,
  onSaved,
  onDelete,
}) {
  const isNew = !server;
  const draftId = useRef(
    "mcp-" + Date.now().toString(36) + Math.random().toString(36).slice(2, 7),
  );
  const serverId = isNew ? draftId.current : server.id;
  const authSecret = isNew
    ? mcpSecretName(serverId, "authorization")
    : server.authorization_secret || mcpSecretName(serverId, "authorization");
  const cookieSecret = isNew
    ? mcpSecretName(serverId, "cookie")
    : server.cookie_secret || mcpSecretName(serverId, "cookie");
  const present = (server && server.secret_present) || {};
  const [name, setName] = useState(server ? server.name || "" : "");
  const [url, setUrl] = useState(server ? server.url || "" : "");
  const [authorization, setAuthorization] = useState("");
  const [cookie, setCookie] = useState("");
  const [enabled, setEnabled] = useState(
    server ? server.enabled !== false : true,
  );
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");

  const save = async () => {
    if (busy) return;
    setError("");
    const cleanName = name.trim();
    const cleanUrl = url.trim().replace(/\/+$/, "");
    if (!cleanName) {
      setError("نام سرور MCP را وارد کنید.");
      return;
    }
    if (!/^https?:\/\//i.test(cleanUrl)) {
      setError("آدرس سرور MCP باید با http:// یا https:// شروع شود.");
      return;
    }
    const auth = authorization.trim();
    const cookieValue = cookie.trim();
    setBusy("save");
    let payload = null;
    try {
      if (auth) saveSecret(authSecret, auth);
      if (cookieValue) saveSecret(cookieSecret, cookieValue);
      const response = await runTool(
        "mcp.servers.save",
        {
          id: serverId,
          name: cleanName,
          url: cleanUrl,
          enabled,
          authorization_secret: authSecret,
          cookie_secret: cookieSecret,
        },
        "mcp",
      );
      payload = providerToolResult(response) || {};
    } catch (caught) {
      setError(errorMessage(caught));
      return;
    } finally {
      setBusy("");
    }
    onSaved(payload, cleanName);
  };

  return html`
    <div
      class="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label=${isNew ? "افزودن سرور MCP" : "ویرایش سرور MCP"}
      data-testid="mcp-server-modal"
    >
      <div class="modal modal-wide provider-modal">
        <h2 class="modal-title">
          ${isNew ? "افزودن MCP" : "ویرایش سرور MCP"}
        </h2>
        ${error ? html`<div class="error-box">${error}</div>` : null}
        <div class="field">
          <label for="mcp-server-name">نام سرور</label>
          <input
            id="mcp-server-name"
            class="input"
            type="text"
            placeholder="مثلاً سرور ابزارهای فروشگاه"
            value=${name}
            disabled=${!!busy}
            onInput=${(event) => {
              setError("");
              setName(event.currentTarget.value);
            }}
          />
        </div>
        <div class="field">
          <label for="mcp-server-url">آدرس سرور MCP</label>
          <input
            id="mcp-server-url"
            class="input"
            dir="ltr"
            type="url"
            placeholder="https://example.com/mcp"
            value=${url}
            disabled=${!!busy}
            onInput=${(event) => {
              setError("");
              setUrl(event.currentTarget.value);
            }}
          />
          <span class="hint">
            نشانی کامل سرور Streamable HTTP، مثلاً
            <code dir="ltr">https://example.com/mcp</code>
          </span>
        </div>
        <div class="field">
          <label for="mcp-server-authorization">
            Authorization (اختیاری)
          </label>
          <input
            id="mcp-server-authorization"
            class="input"
            dir="ltr"
            type="password"
            autocomplete="off"
            placeholder=${present.authorization
              ? "ذخیره‌شده در Keystore؛ برای تغییر مقدار جدید را وارد کنید"
              : "Bearer … یا Basic …"}
            value=${authorization}
            disabled=${!!busy}
            onInput=${(event) => setAuthorization(event.currentTarget.value)}
          />
          <span class="hint">
            ${present.authorization
              ? "✓ در Keystore ذخیره شده است"
              : "هنوز ذخیره نشده است"}
          </span>
        </div>
        <div class="field">
          <label for="mcp-server-cookie">Cookie (اختیاری)</label>
          <input
            id="mcp-server-cookie"
            class="input"
            dir="ltr"
            type="password"
            autocomplete="off"
            placeholder=${present.cookie
              ? "ذخیره‌شده در Keystore؛ برای تغییر مقدار جدید را وارد کنید"
              : "__test=…"}
            value=${cookie}
            disabled=${!!busy}
            onInput=${(event) => setCookie(event.currentTarget.value)}
          />
          <span class="hint">
            ${present.cookie
              ? "✓ در Keystore ذخیره شده است"
              : "هنوز ذخیره نشده است"}
          </span>
        </div>
        <div class="field">
          <label class="provider-toggle">
            <input
              id="mcp-server-enabled"
              type="checkbox"
              checked=${enabled}
              disabled=${!!busy}
              onChange=${(event) =>
                setEnabled(event.currentTarget.checked)}
            />
            <span>سرور فعال باشد</span>
          </label>
          <span class="hint">
            سرور غیرفعال در فهرست می‌ماند ولی تا فعال‌کردن دوباره قابل اتصال
            نیست.
          </span>
        </div>
        <div class="row top-gap">
          <button
            type="button"
            class="btn btn-primary grow"
            disabled=${!!busy}
            onClick=${save}
          >
            ${busy === "save" ? "در حال ذخیره…" : "ذخیرهٔ سرور"}
          </button>
          <button
            type="button"
            class="btn btn-ghost grow"
            disabled=${!!busy}
            onClick=${onClose}
          >
            انصراف
          </button>
        </div>
        ${!isNew && onDelete
          ? html`
              <div class="row top-gap">
                <button
                  type="button"
                  class="btn btn-danger btn-small"
                  disabled=${!!busy}
                  onClick=${() => onDelete(server)}
                >
                  حذف سرور
                </button>
              </div>
            `
          : null}
      </div>
    </div>
  `;
}

function McpPage() {
  const [plugin, setPlugin] = useState(null);
  const [servers, setServers] = useState([]);
  const [toolsById, setToolsById] = useState({});
  const [toolErrors, setToolErrors] = useState({});
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [serverModal, setServerModal] = useState(null);
  const modalCounter = useRef(0);
  const confirmDialog = useConfirm();
  const confirmRef = useRef(confirmDialog.confirm);
  confirmRef.current = confirmDialog.confirm;

  const runTool = useCallback(async (tool, input, target) => {
    let result = await callTool(tool, input, target);
    if (result && result.requires_approval) {
      if (
        !(await confirmRef.current(
          "این عملیات نیاز به تأیید دارد. تأیید می‌کنید؟",
        ))
      ) {
        throw new Error("عملیات تأیید نشد.");
      }
      result = await callTool(tool, input, target, result.approval);
    }
    return result;
  }, []);

  const applyServers = useCallback((payload) => {
    if (payload && Array.isArray(payload.servers)) {
      setServers(payload.servers);
      return payload.servers;
    }
    return null;
  }, []);

  const refreshServers = useCallback(async () => {
    const response = await callTool("mcp.servers.list", {}, "mcp");
    return applyServers(providerToolResult(response) || {});
  }, [applyServers]);

  const refreshTools = useCallback(async (id) => {
    setToolErrors((previous) => ({ ...previous, [id]: "" }));
    try {
      const response = await callTool("mcp.tools.list", { id }, "mcp");
      const data = providerToolResult(response) || {};
      const list = Array.isArray(data.tools) ? data.tools : [];
      setToolsById((previous) => ({ ...previous, [id]: list }));
      return list;
    } catch (caught) {
      setToolErrors((previous) => ({
        ...previous,
        [id]: errorMessage(caught),
      }));
      setToolsById((previous) => ({ ...previous, [id]: [] }));
      return null;
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      setLoading(true);
      try {
        const data = await api("/plugins");
        const body = (data && data.result) || {};
        const list = Array.isArray(body) ? body : body.plugins || [];
        const found = list.find((item) => item.id === "mcp") || null;
        if (cancelled) return;
        setPlugin(found);
        if (
          found &&
          found.enabled !== false &&
          (!found.status || found.status === "loaded")
        ) {
          const response = await callTool("mcp.servers.list", {}, "mcp");
          if (cancelled) return;
          const payload = providerToolResult(response) || {};
          const items = Array.isArray(payload.servers) ? payload.servers : [];
          setServers(items);
          for (const item of items) {
            if (item && item.connected) {
              await refreshTools(item.id);
            }
          }
        }
      } catch (caught) {
        if (!cancelled) setError(errorMessage(caught));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [refreshTools]);

  const mcpReady = Boolean(
    plugin &&
      plugin.enabled !== false &&
      (!plugin.status || plugin.status === "loaded"),
  );

  const openNewServer = () => {
    modalCounter.current += 1;
    setError("");
    setNotice("");
    setServerModal({ key: "new-" + modalCounter.current, server: null });
  };

  const openEditServer = (server) => {
    modalCounter.current += 1;
    setError("");
    setNotice("");
    setServerModal({
      key: "edit-" + server.id + "-" + modalCounter.current,
      server,
    });
  };

  const closeModal = () => setServerModal(null);

  const handleSaved = (payload, savedName) => {
    const applied = applyServers(payload);
    if (!applied) {
      refreshServers().catch((caught) => setError(errorMessage(caught)));
    }
    setServerModal(null);
    setNotice("سرور MCP ذخیره شد: " + savedName);
  };

  const removeServer = useCallback(
    async (server) => {
      const approved = await confirmDialog.confirm(
        "سرور «" + (server.name || server.id) + "» حذف شود؟",
      );
      if (!approved) return false;
      setBusy("delete:" + server.id);
      setError("");
      setNotice("");
      try {
        const response = await runTool(
          "mcp.servers.delete",
          { id: server.id },
          "mcp",
        );
        const applied = applyServers(providerToolResult(response));
        if (!applied) await refreshServers();
        setServerModal(null);
        setToolsById((previous) => {
          const next = { ...previous };
          delete next[server.id];
          return next;
        });
        setNotice("سرور MCP حذف شد: " + (server.name || server.id));
        return true;
      } catch (caught) {
        setError(errorMessage(caught));
        return false;
      } finally {
        setBusy("");
      }
    },
    [applyServers, confirmDialog, refreshServers, runTool],
  );

  const toggleServer = async (server) => {
    if (busy) return;
    const enabled = !(server.enabled !== false);
    setBusy("toggle:" + server.id);
    setError("");
    setNotice("");
    try {
      const response = await runTool(
        "mcp.servers.setEnabled",
        { id: server.id, enabled },
        "mcp",
      );
      const applied = applyServers(providerToolResult(response));
      if (!applied) await refreshServers();
      if (!enabled) {
        setToolsById((previous) => {
          const next = { ...previous };
          delete next[server.id];
          return next;
        });
      }
      setNotice(
        (enabled ? "سرور فعال شد: " : "سرور غیرفعال شد: ") +
          (server.name || server.id),
      );
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const connectServer = async (server) => {
    if (busy) return;
    setBusy("connect:" + server.id);
    setError("");
    setNotice("");
    try {
      await runTool("mcp.connect", { id: server.id }, "mcp");
      await refreshServers();
      await refreshTools(server.id);
      setNotice("اتصال برقرار شد: " + (server.name || server.id));
    } catch (caught) {
      setError(errorMessage(caught));
      try {
        await refreshServers();
      } catch (_) {
        /* keep the connect error visible */
      }
    } finally {
      setBusy("");
    }
  };

  const disconnectServer = async (server) => {
    if (busy) return;
    setBusy("disconnect:" + server.id);
    setError("");
    setNotice("");
    try {
      await runTool("mcp.disconnect", { id: server.id }, "mcp");
      await refreshServers();
      setToolsById((previous) => {
        const next = { ...previous };
        delete next[server.id];
        return next;
      });
      setNotice("اتصال قطع شد: " + (server.name || server.id));
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const reloadTools = async (server) => {
    if (busy) return;
    setBusy("tools:" + server.id);
    setError("");
    setNotice("");
    try {
      const list = await refreshTools(server.id);
      if (list) {
        setNotice(
          list.length > 0
            ? "فهرست ابزارها به‌روزرسانی شد."
            : "سرور متصل است ولی ابزاری برنگرداند.",
        );
      }
    } finally {
      setBusy("");
    }
  };

  return html`
    <div class="stack provider-page" data-testid="mcp-page">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}
      ${!loading && !error && !mcpReady
        ? html`
            <div class="warn-box">
              پلاگین «mcp» فعال یا بارگذاری نشده است. برای مدیریت سرورها ابتدا
              آن را از بخش «پلاگین‌ها» نصب و فعال کنید.
            </div>
          `
        : null}

      <section class="card">
        <div class="row-between">
          <div class="provider-intro">
            <h2>MCP</h2>
            <p class="muted">
              سرورهای Model Context Protocol را مدیریت کنید؛ هر سرور می‌تواند
              جداگانه فعال، متصل و دارای ابزارهای مخصوص خود باشد.
            </p>
          </div>
          <button
            type="button"
            class="btn btn-primary"
            disabled=${!mcpReady || !!busy || loading}
            onClick=${openNewServer}
          >
            افزودن MCP
          </button>
        </div>
      </section>

      <div class="provider-list" data-testid="mcp-list">
        ${loading
          ? html`
              <div class="card">
                <p class="muted">در حال بارگذاری سرورهای MCP…</p>
              </div>
            `
          : servers.map((server) => {
              const enabled = server.enabled !== false;
              const connected = Boolean(server.connected);
              const present = server.secret_present || {};
              const tools = toolsById[server.id];
              const toolsError = toolErrors[server.id] || "";
              return html`
                <section
                  class="card stack provider-card"
                  key=${server.id}
                  data-server-id=${server.id}
                >
                  <div class="row-between">
                    <div class="provider-heading">
                      <h2>${server.name || "بدون نام"}</h2>
                      <span class="muted provider-url" dir="ltr">
                        ${server.url}
                      </span>
                    </div>
                    <div class="row">
                      <span class="badge ${enabled ? "ok" : "failed"}">
                        ${enabled ? "فعال" : "غیرفعال"}
                      </span>
                      <span class="badge ${connected ? "ok" : ""}">
                        ${connected ? "متصل" : "قطع"}
                      </span>
                    </div>
                  </div>
                  <div class="provider-meta">
                    <span>
                      Authorization:
                      ${present.authorization ? "ذخیره‌شده" : "ذخیره‌نشده"}
                    </span>
                    <span>
                      Cookie:
                      ${present.cookie ? "ذخیره‌شده" : "ذخیره‌نشده"}
                    </span>
                    ${connected && server.protocol_version
                      ? html`
                          <span>
                            پروتکل:
                            <span dir="ltr">${server.protocol_version}</span>
                          </span>
                        `
                      : null}
                  </div>
                  <div class="provider-actions">
                    <button
                      type="button"
                      class="btn btn-small btn-primary"
                      disabled=${!!busy}
                      onClick=${() => openEditServer(server)}
                    >
                      تنظیمات
                    </button>
                    ${connected
                      ? html`
                          <button
                            type="button"
                            class="btn btn-small"
                            disabled=${!!busy}
                            onClick=${() => disconnectServer(server)}
                          >
                            ${busy === "disconnect:" + server.id
                              ? "در حال قطع…"
                              : "قطع اتصال"}
                          </button>
                        `
                      : html`
                          <button
                            type="button"
                            class="btn btn-small btn-primary"
                            disabled=${!enabled || !!busy}
                            onClick=${() => connectServer(server)}
                          >
                            ${busy === "connect:" + server.id
                              ? "در حال اتصال…"
                              : "اتصال"}
                          </button>
                        `}
                    <button
                      type="button"
                      class="btn btn-small"
                      disabled=${!!busy}
                      onClick=${() => toggleServer(server)}
                    >
                      ${busy === "toggle:" + server.id
                        ? "در حال تغییر…"
                        : enabled
                          ? "غیرفعال کردن"
                          : "فعال کردن"}
                    </button>
                    <button
                      type="button"
                      class="btn btn-small btn-danger"
                      disabled=${!!busy}
                      onClick=${() => removeServer(server)}
                    >
                      ${busy === "delete:" + server.id
                        ? "در حال حذف…"
                        : "حذف"}
                    </button>
                  </div>
                  ${connected
                    ? html`
                        <section
                          class="stack"
                          data-testid="mcp-tools"
                          data-server-id=${server.id}
                        >
                          <div class="row-between">
                            <h3>ابزارهای سرور</h3>
                            <button
                              type="button"
                              class="btn btn-small"
                              disabled=${!!busy}
                              onClick=${() => reloadTools(server)}
                            >
                              ${busy === "tools:" + server.id
                                ? "در حال دریافت…"
                                : "به‌روزرسانی"}
                            </button>
                          </div>
                          ${toolsError
                            ? html`<div class="error-box">${toolsError}</div>`
                            : null}
                          ${tools === undefined && !toolsError
                            ? html`<p class="muted">
                                در حال دریافت ابزارهای سرور…
                              </p>`
                            : null}
                          ${Array.isArray(tools) && tools.length === 0
                            ? html`<p class="muted">
                                این سرور ابزاری برنگرداند.
                              </p>`
                            : null}
                          ${Array.isArray(tools)
                            ? tools.map(
                                (tool, index) => html`
                                  <div
                                    class="mcp-tool"
                                    key=${(tool && tool.name) ||
                                    "tool-" + index}
                                  >
                                    <strong dir="ltr">
                                      ${(tool && tool.name) || "بی‌نام"}
                                    </strong>
                                    ${tool && tool.description
                                      ? html`<span class="hint">
                                          ${tool.description}
                                        </span>`
                                      : null}
                                  </div>
                                `,
                              )
                            : null}
                        </section>
                      `
                    : null}
                </section>
              `;
            })}

        ${!loading && servers.length === 0 && mcpReady
          ? html`
              <div class="card">
                <p class="muted">
                  هنوز سرور MCP ثبت نشده است. با «افزودن MCP» اولین سرور را
                  اضافه کنید.
                </p>
              </div>
            `
          : null}
      </div>

      ${serverModal
        ? html`
            <${McpServerModal}
              key=${serverModal.key}
              server=${serverModal.server}
              runTool=${runTool}
              onClose=${closeModal}
              onSaved=${handleSaved}
              onDelete=${removeServer}
            />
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

function SettingsPage({ model, models, onModel, onOpenPackages }) {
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

      ${onOpenPackages
        ? html`<section class="card stack">
            <div class="row-between">
              <div>
                <h2>بسته‌ها و به‌روزرسانی‌ها</h2>
                <p class="muted small">
                  نصب و به‌روزرسانی UI، هسته و پلاگین‌ها از کاتالوگ.
                </p>
              </div>
              <button
                type="button"
                class="btn btn-primary btn-small"
                onClick=${onOpenPackages}
              >
                <${Icon} name="package" size=${16} /> بسته‌ها
              </button>
            </div>
          </section>`
        : null}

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
  const errorRef = useRef(null);
  const [accessMode, setAccessMode] = useState("");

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

  useEffect(() => {
    let cancelled = false;
    api("/access")
      .then((data) => {
        if (cancelled) return;
        const mode = data && data.result && data.result.mode;
        setAccessMode(typeof mode === "string" ? mode : "");
      })
      .catch(() => {
        /* the file manager still works when /access is unavailable */
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    // Writes are done from the form below the list; without this the error
    // box at the top of the page can be off-screen on a phone, so a refused
    // write looks like a tap that did nothing.
    if (
      error &&
      errorRef.current &&
      typeof errorRef.current.scrollIntoView === "function"
    ) {
      errorRef.current.scrollIntoView({ block: "nearest" });
    }
  }, [error]);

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
      ${notice ? html`<div class="notice" role="status">${notice}</div>` : null}
      ${error
        ? html`<div class="error-box" role="alert" ref=${errorRef}>${error}</div>`
        : null}
      ${accessMode === "readonly"
        ? html`<div class="warn-box">
            حالت دسترسی روی «فقط‌خواندنی» است؛ ساخت، بارگذاری، ویرایش و حذف
            فایل انجام نمی‌شود. برای فعال‌شدن، از آیکن سپر در صفحهٔ چت یا بخش
            تنظیمات، حالت «بپرس» یا «کامل» را انتخاب کنید.
          </div>`
        : null}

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
/* Providers page                                                      */
/* ------------------------------------------------------------------ */

function providerToolResult(response) {
  if (
    response &&
    typeof response === "object" &&
    Object.prototype.hasOwnProperty.call(response, "result")
  ) {
    return response.result;
  }
  return response;
}

function providerKeyPresent(profile, keyName) {
  if (
    profile &&
    profile.key_present &&
    typeof profile.key_present === "object" &&
    Object.prototype.hasOwnProperty.call(profile.key_present, keyName)
  ) {
    return Boolean(profile.key_present[keyName]);
  }
  return hasSecret(keyName);
}

function providerSecretName(prefix, index) {
  const safe = String(prefix || "profile")
    .toLowerCase()
    .replace(/[^a-z0-9_.-]/g, "_")
    .slice(0, 80);
  return ("model_openai_" + safe + "_key_" + index).slice(0, 128);
}

function providerNormalizeModels(list) {
  const seen = new Set();
  const result = [];
  for (const item of Array.isArray(list) ? list : []) {
    const raw = typeof item === "string" ? item : item && (item.id || item.name);
    const id = raw === undefined || raw === null ? "" : String(raw).trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const name =
      item && typeof item === "object" && item.name ? String(item.name) : id;
    result.push({ id, name });
  }
  return result;
}

function providerPickerModels(selected, fetched) {
  const fetchedIds = new Set(fetched.map((model) => model.id));
  const extras = (Array.isArray(selected) ? selected : [])
    .filter((id) => id && !fetchedIds.has(id))
    .map((id) => ({ id, name: id, extra: true }));
  return [...extras, ...fetched];
}

function ProviderModelPicker({ models, initialChecked, onApply, onClose }) {
  const [checked, setChecked] = useState(() => [...(initialChecked || [])]);
  const [error, setError] = useState("");
  const allIds = useMemo(() => models.map((model) => model.id), [models]);

  const toggle = (id) => {
    setError("");
    setChecked((previous) =>
      previous.includes(id)
        ? previous.filter((item) => item !== id)
        : [...previous, id],
    );
  };

  const selectAll = () => {
    setError("");
    setChecked([...allIds]);
  };

  const deselectAll = () => {
    setError("");
    setChecked([]);
  };

  const apply = () => {
    const chosen = allIds.filter((id) => checked.includes(id));
    if (chosen.length === 0) {
      setError("حداقل یک مدل انتخاب کنید.");
      return;
    }
    onApply(chosen);
  };

  return html`
    <div
      class="modal-backdrop nested"
      role="dialog"
      aria-modal="true"
      aria-label="انتخاب مدل‌ها"
      onClick=${(event) => {
        if (event.target === event.currentTarget) {
          event.stopPropagation();
          onClose();
        }
      }}
    >
      <div class="modal modal-wide">
        <h2 class="modal-title">انتخاب مدل‌ها</h2>
        <p class="muted">
          مدل‌هایی را که می‌خواهید این پروفایل ارائه دهد تیک بزنید.
        </p>
        <div class="row model-picker-toolbar">
          <button
            type="button"
            class="btn btn-small"
            onClick=${selectAll}
          >
            انتخاب همه
          </button>
          <button
            type="button"
            class="btn btn-small"
            onClick=${deselectAll}
          >
            لغو انتخاب همه
          </button>
          <span class="muted">
            ${faNumber(checked.length)} از ${faNumber(models.length)} انتخاب شده
          </span>
        </div>
        <div class="model-picker-list" role="group" aria-label="فهرست مدل‌ها">
          ${models.map(
            (model) => html`
              <label class="model-picker-row" key=${model.id}>
                <input
                  type="checkbox"
                  checked=${checked.includes(model.id)}
                  onChange=${() => toggle(model.id)}
                />
                <span class="model-picker-id" dir="ltr">${model.id}</span>
                ${model.extra
                  ? html`<span class="badge disabled">از قبل انتخاب‌شده</span>`
                  : null}
              </label>
            `,
          )}
        </div>
        ${error ? html`<div class="error-box top-gap">${error}</div>` : null}
        <div class="row top-gap">
          <button
            type="button"
            class="btn btn-primary grow"
            onClick=${apply}
          >
            ذخیره
          </button>
          <button type="button" class="btn btn-ghost grow" onClick=${onClose}>
            انصراف
          </button>
        </div>
      </div>
    </div>
  `;
}

function ProviderProfileModal({
  profile,
  relayUrl,
  runTool,
  onClose,
  onSaved,
  onDelete,
}) {
  const isNew = !profile;
  const draftKey = useRef(
    "p" + Date.now().toString(36) + Math.random().toString(36).slice(2, 7),
  );
  const keyCounter = useRef(0);
  const [name, setName] = useState(profile ? profile.name || "" : "");
  const [baseUrl, setBaseUrl] = useState(
    profile ? profile.base_url || "" : "https://api.openai.com/v1",
  );
  const [keys, setKeys] = useState(() => {
    if (profile && Array.isArray(profile.keys) && profile.keys.length > 0) {
      return profile.keys.map((keyName) => ({
        name: keyName,
        value: "",
        present: providerKeyPresent(profile, keyName),
      }));
    }
    keyCounter.current = 1;
    return [
      {
        name: providerSecretName(draftKey.current, 1),
        value: "",
        present: false,
      },
    ];
  });
  const [models, setModels] = useState(() =>
    profile && Array.isArray(profile.models) ? [...profile.models] : [],
  );
  const [defaultModel, setDefaultModel] = useState(() =>
    profile && profile.default_model ? profile.default_model : "",
  );
  const [relayEnabled, setRelayEnabled] = useState(
    Boolean(profile && profile.relay_enabled),
  );
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [picker, setPicker] = useState(null);

  const addKey = () => {
    setError("");
    let index = keyCounter.current + 1;
    let secretName = providerSecretName(draftKey.current, index);
    while (keys.some((row) => row.name === secretName)) {
      index += 1;
      secretName = providerSecretName(draftKey.current, index);
    }
    keyCounter.current = index;
    setKeys((rows) => [
      ...rows,
      { name: secretName, value: "", present: false },
    ]);
  };

  const updateKeyValue = (index, value) => {
    setError("");
    setKeys((rows) =>
      rows.map((row, rowIndex) =>
        rowIndex === index ? { ...row, value } : row,
      ),
    );
  };

  const removeKey = (index) => {
    setError("");
    setKeys((rows) =>
      rows.length > 1 ? rows.filter((_, rowIndex) => rowIndex !== index) : rows,
    );
  };

  const resolvedKeys = useCallback(
    () => keys.filter((row) => row.present || row.value.trim() !== ""),
    [keys],
  );

  const loadModels = async () => {
    if (busy) return;
    setError("");
    const cleanUrl = baseUrl.trim().replace(/\/+$/, "");
    if (!/^https?:\/\//i.test(cleanUrl)) {
      setError("آدرس API باید با http:// یا https:// شروع شود.");
      return;
    }
    const validKeys = resolvedKeys();
    if (validKeys.length === 0) {
      setError("برای بارگذاری مدل‌ها حداقل یک کلید API لازم است.");
      return;
    }
    setBusy("models");
    try {
      for (const row of validKeys) {
        if (row.value.trim() !== "") saveSecret(row.name, row.value.trim());
      }
      const response = await runTool(
        "model.list_models",
        {
          base_url: cleanUrl,
          keys: validKeys.map((row) => row.name),
          relay_enabled: relayEnabled,
          relay_url: relayUrl || "",
        },
        "model-openai",
      );
      const payload = providerToolResult(response) || {};
      const fetched = providerNormalizeModels(payload.models);
      if (fetched.length === 0) {
        throw new Error("این ارائه‌دهنده هیچ مدلی برنگرداند.");
      }
      setKeys((rows) =>
        rows.map((row) =>
          row.value.trim() !== ""
            ? { ...row, value: "", present: true }
            : row,
        ),
      );
      const combined = providerPickerModels(models, fetched);
      setPicker({
        models: combined,
        checked: models.filter((id) => combined.some((m) => m.id === id)),
      });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  const applyPickedModels = (chosen) => {
    setModels(chosen);
    setDefaultModel((current) =>
      chosen.includes(current) ? current : chosen[0] || "",
    );
    setPicker(null);
    setError("");
  };

  const save = async () => {
    if (busy) return;
    setError("");
    const cleanName = name.trim();
    const cleanUrl = baseUrl.trim().replace(/\/+$/, "");
    if (!cleanName) {
      setError("نام پروفایل را وارد کنید.");
      return;
    }
    if (!/^https?:\/\//i.test(cleanUrl)) {
      setError("آدرس API باید با http:// یا https:// شروع شود.");
      return;
    }
    const validKeys = resolvedKeys();
    if (validKeys.length === 0) {
      setError("حداقل یک کلید API وارد کنید.");
      return;
    }
    if (models.length === 0) {
      setError(
        "حداقل یک مدل انتخاب کنید؛ ابتدا «بارگذاری مدل‌ها» را بزنید.",
      );
      return;
    }
    const chosenDefault = models.includes(defaultModel)
      ? defaultModel
      : models[0];
    setBusy("save");
    let payload = null;
    try {
      for (const row of validKeys) {
        if (row.value.trim() !== "") {
          saveSecret(row.name, row.value.trim());
        }
      }
      const input = {
        name: cleanName,
        base_url: cleanUrl,
        keys: validKeys.map((row) => row.name),
        models,
        default_model: chosenDefault,
        relay_enabled: relayEnabled,
      };
      if (!isNew) input.id = profile.id;
      const response = await runTool(
        "model.profiles.save",
        input,
        "model-openai",
      );
      payload = providerToolResult(response) || {};
    } catch (caught) {
      setError(errorMessage(caught));
      return;
    } finally {
      setBusy("");
    }
    onSaved(payload, cleanName);
  };

  return html`
    <div
      class="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label=${isNew ? "افزودن پروفایل" : "ویرایش پروفایل"}
    >
      <div class="modal modal-wide provider-modal">
        <h2 class="modal-title">
          ${isNew ? "افزودن پروفایل" : "ویرایش پروفایل"}
        </h2>
        ${error ? html`<div class="error-box">${error}</div>` : null}
        <div class="field">
          <label for="provider-profile-name">نام پروفایل</label>
          <input
            id="provider-profile-name"
            class="input"
            type="text"
            placeholder="مثلاً OpenAI یا Vercel"
            value=${name}
            disabled=${!!busy}
            onInput=${(event) => {
              setError("");
              setName(event.currentTarget.value);
            }}
          />
        </div>
        <div class="field">
          <label for="provider-profile-base-url">آدرس API (Base URL)</label>
          <input
            id="provider-profile-base-url"
            class="input"
            dir="ltr"
            type="url"
            placeholder="https://api.openai.com/v1"
            value=${baseUrl}
            disabled=${!!busy}
            onInput=${(event) => {
              setError("");
              setBaseUrl(event.currentTarget.value);
            }}
          />
          <span class="hint">
            ریشهٔ API سازگار با OpenAI، بدون /chat/completions
          </span>
        </div>
        <div class="field">
          <div class="row-between">
            <label>کلیدهای API</label>
            <button
              type="button"
              class="btn btn-small"
              disabled=${!!busy}
              onClick=${addKey}
            >
              + افزودن کلید
            </button>
          </div>
          <div class="stack provider-key-list">
            ${keys.map(
              (row, index) => html`
                <div class="provider-key-row" key=${row.name}>
                  <input
                    class="input"
                    dir="ltr"
                    type="password"
                    autocomplete="off"
                    aria-label=${"کلید API " + faNumber(index + 1)}
                    placeholder=${row.present
                      ? "ذخیره‌شده در Keystore؛ برای تغییر، کلید جدید را وارد کنید"
                      : "sk-..."}
                    value=${row.value}
                    disabled=${!!busy}
                    onInput=${(event) =>
                      updateKeyValue(index, event.currentTarget.value)}
                  />
                  ${row.present
                    ? html`<span class="badge ok">ذخیره‌شده</span>`
                    : null}
                  <button
                    type="button"
                    class="btn btn-small btn-ghost"
                    aria-label=${"حذف کلید " + faNumber(index + 1)}
                    disabled=${keys.length <= 1 || !!busy}
                    onClick=${() => removeKey(index)}
                  >
                    حذف
                  </button>
                </div>
              `,
            )}
          </div>
          <span class="hint">
            درخواست‌ها به‌صورت چرخشی (Round-robin) بین کلیدها پخش می‌شوند؛ اگر
            کلیدی خطای ۴۰۱، ۴۰۲، ۴۰۳ یا ۴۲۹ بدهد، کلید بعدی امتحان می‌شود.
          </span>
        </div>
        <div class="field">
          <div class="row-between">
            <label>مدل‌ها</label>
            <button
              type="button"
              class="btn btn-small btn-primary"
              disabled=${!!busy}
              onClick=${loadModels}
            >
              ${busy === "models" ? "در حال بارگذاری…" : "بارگذاری مدل‌ها"}
            </button>
          </div>
          ${models.length > 0
            ? html`
                <div class="row provider-models">
                  ${models.map(
                    (id) => html`
                      <span class="chip provider-model-chip" key=${id} dir="ltr">
                        ${id}
                      </span>
                    `,
                  )}
                </div>
              `
            : html`
                <span class="hint">
                  هنوز مدلی انتخاب نشده است. «بارگذاری مدل‌ها» فهرست مدل‌های
                  ارائه‌دهنده را می‌آورد تا انتخاب کنید.
                </span>
              `}
        </div>
        <div class="field">
          <label for="provider-profile-default-model">مدل پیش‌فرض</label>
          <select
            id="provider-profile-default-model"
            class="select"
            value=${models.includes(defaultModel)
              ? defaultModel
              : models[0] || ""}
            disabled=${models.length === 0 || !!busy}
            onChange=${(event) =>
              setDefaultModel(event.currentTarget.value)}
          >
            ${models.length === 0
              ? html`<option value="">—</option>`
              : models.map(
                  (id) =>
                    html`<option key=${id} value=${id}>${id}</option>`,
                )}
          </select>
        </div>
        <div class="field">
          <label class="provider-toggle">
            <input
              type="checkbox"
              checked=${relayEnabled}
              disabled=${!!busy}
              onChange=${(event) =>
                setRelayEnabled(event.currentTarget.checked)}
            />
            <span>عبور درخواست‌های این پروفایل از رله</span>
          </label>
          ${relayEnabled && !relayUrl
            ? html`
                <span class="hint provider-warn-text">
                  آدرس رله هنوز ذخیره نشده است؛ تا ذخیرهٔ آن در پایین صفحه،
                  درخواست‌ها مستقیم ارسال می‌شوند.
                </span>
              `
            : html`
                <span class="hint">
                  وقتی رله فعال باشد، درخواست‌ها با سربرگ‌های
                  <code dir="ltr">x-relay-target</code> و
                  <code dir="ltr">x-relay-path</code> به آدرس رله فرستاده
                  می‌شوند.
                </span>
              `}
        </div>
        <div class="row top-gap">
          <button
            type="button"
            class="btn btn-primary grow"
            disabled=${!!busy}
            onClick=${save}
          >
            ${busy === "save" ? "در حال ذخیره…" : "ذخیرهٔ پروفایل"}
          </button>
          <button
            type="button"
            class="btn btn-ghost grow"
            disabled=${!!busy}
            onClick=${onClose}
          >
            انصراف
          </button>
        </div>
        ${!isNew && onDelete
          ? html`
              <div class="row top-gap">
                <button
                  type="button"
                  class="btn btn-danger btn-small"
                  disabled=${!!busy}
                  onClick=${() => onDelete(profile)}
                >
                  حذف پروفایل
                </button>
              </div>
            `
          : null}
        ${picker
          ? html`
              <${ProviderModelPicker}
                key="picker"
                models=${picker.models}
                initialChecked=${picker.checked}
                onApply=${applyPickedModels}
                onClose=${() => setPicker(null)}
              />
            `
          : null}
      </div>
    </div>
  `;
}

function ProvidersPage({ onRefreshModels } = {}) {
  const [plugins, setPlugins] = useState([]);
  const [profiles, setProfiles] = useState([]);
  const [relayUrl, setRelayUrl] = useState("");
  const [relayDraft, setRelayDraft] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [profileModal, setProfileModal] = useState(null);
  const modalCounter = useRef(0);
  const confirmDialog = useConfirm();
  const confirmRef = useRef(confirmDialog.confirm);
  confirmRef.current = confirmDialog.confirm;

  const runTool = useCallback(async (tool, input, plugin) => {
    let result = await callTool(tool, input, plugin);
    if (result && result.requires_approval) {
      if (
        !(await confirmRef.current(
          "این عملیات نیاز به تأیید دارد. تأیید می‌کنید؟",
        ))
      ) {
        throw new Error("عملیات تأیید نشد.");
      }
      result = await callTool(tool, input, plugin, result.approval);
    }
    return result;
  }, []);

  const applyPayload = useCallback((payload) => {
    if (!payload || typeof payload !== "object") return;
    if (Array.isArray(payload.profiles)) setProfiles(payload.profiles);
    if (payload.relay_url !== undefined) {
      const url = payload.relay_url || "";
      setRelayUrl(url);
      setRelayDraft(url);
    }
  }, []);

  const refreshCatalog = useCallback(() => {
    if (typeof onRefreshModels === "function") onRefreshModels();
  }, [onRefreshModels]);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const data = await api("/plugins");
      const body = (data && data.result) || {};
      const list = Array.isArray(body) ? body : body.plugins || [];
      setPlugins(list);
      const modelPlugin = list.find((plugin) => plugin.id === "model-openai");
      if (modelPlugin) {
        const response = await runTool(
          "model.profiles.list",
          {},
          "model-openai",
        );
        applyPayload(providerToolResult(response));
      }
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setLoading(false);
    }
  }, [applyPayload, runTool]);

  useEffect(() => {
    load();
  }, [load]);

  const modelPlugin = useMemo(
    () => plugins.find((plugin) => plugin.id === "model-openai") || null,
    [plugins],
  );
  const providerReady = Boolean(
    modelPlugin &&
      modelPlugin.enabled !== false &&
      (!modelPlugin.status || modelPlugin.status === "loaded"),
  );

  const openNewProfile = () => {
    modalCounter.current += 1;
    setError("");
    setNotice("");
    setProfileModal({
      key: "new-" + modalCounter.current,
      profile: null,
    });
  };

  const openEditProfile = (profile) => {
    modalCounter.current += 1;
    setError("");
    setNotice("");
    setProfileModal({
      key: "edit-" + profile.id + "-" + modalCounter.current,
      profile,
    });
  };

  const closeModal = () => setProfileModal(null);

  const handleSaved = (payload, savedName) => {
    applyPayload(payload);
    setProfileModal(null);
    setNotice("پروفایل ذخیره شد: " + savedName);
    refreshCatalog();
  };

  const removeProfile = useCallback(
    async (profile) => {
      const approved = await confirmDialog.confirm(
        "پروفایل «" + (profile.name || profile.id) + "» حذف شود؟",
      );
      if (!approved) return false;
      setBusy("delete:" + profile.id);
      setError("");
      setNotice("");
      try {
        const response = await runTool(
          "model.profiles.delete",
          { id: profile.id },
          "model-openai",
        );
        applyPayload(providerToolResult(response));
        setProfileModal(null);
        setNotice("پروفایل حذف شد: " + (profile.name || profile.id));
        refreshCatalog();
        return true;
      } catch (caught) {
        setError(errorMessage(caught));
        return false;
      } finally {
        setBusy("");
      }
    },
    [applyPayload, confirmDialog, refreshCatalog, runTool],
  );

  const saveRelay = async () => {
    if (busy) return;
    setError("");
    setNotice("");
    const url = relayDraft.trim();
    if (url && !/^https?:\/\//i.test(url)) {
      setError("آدرس رله باید با http:// یا https:// شروع شود.");
      return;
    }
    setBusy("relay");
    try {
      const response = await runTool(
        "model.relay.set",
        { url },
        "model-openai",
      );
      applyPayload(providerToolResult(response));
      setNotice(url ? "آدرس رله ذخیره شد." : "رله غیرفعال شد.");
      refreshCatalog();
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy("");
    }
  };

  return html`
    <div class="stack provider-page">
      ${notice ? html`<div class="notice">${notice}</div>` : null}
      ${error ? html`<div class="error-box">${error}</div>` : null}
      ${!loading && !error && !providerReady
        ? html`
            <div class="warn-box">
              پلاگین «model-openai» فعال یا بارگذاری نشده است. برای مدیریت
              پروفایل‌ها ابتدا آن را از بخش «پلاگین‌ها» فعال کنید.
            </div>
          `
        : null}

      <section class="card">
        <div class="row-between">
          <div class="provider-intro">
            <h2>ارائه‌دهندگان</h2>
            <p class="muted">
              پروفایل‌های API سازگار با OpenAI را مدیریت کنید؛ مدل‌های همهٔ
              پروفایل‌ها در فهرست مدل‌های چت ادغام می‌شوند و هر درخواست به
              پروفایل مالک مدل می‌رسد.
            </p>
          </div>
          <button
            type="button"
            class="btn btn-primary"
            disabled=${!providerReady || !!busy || loading}
            onClick=${openNewProfile}
          >
            افزودن پروفایل
          </button>
        </div>
      </section>

      <div class="provider-list" data-testid="provider-list">
        <section
          class="card stack provider-card provider-card-fixed"
          data-profile-id="zenproxy"
        >
          <div class="row-between">
            <div class="provider-heading">
              <h2>Zen proxy</h2>
              <span class="muted">
                درگاه رایگان داخلی؛ مدل‌هایی مثل big-pickle همیشه از اینجا
                در دسترس‌اند.
              </span>
            </div>
            <div class="row">
              <span class="badge ok">ثابت</span>
              <span class="badge">همیشه فعال</span>
            </div>
          </div>
          <p class="muted">
            این ارائه‌دهنده همیشه در ابتدای فهرست است، مدل‌هایش با پروفایل‌های
            دیگر ادغام می‌شوند و درخواست‌هایش مستقیم و بدون رله ارسال می‌شوند.
          </p>
        </section>

        ${loading
          ? html`
              <div class="card">
                <p class="muted">در حال بارگذاری پروفایل‌ها…</p>
              </div>
            `
          : profiles.map((profile) => {
              const keyNames = Array.isArray(profile.keys) ? profile.keys : [];
              const profileModels = Array.isArray(profile.models)
                ? profile.models
                : [];
              const missingKeys = keyNames.filter(
                (keyName) => !providerKeyPresent(profile, keyName),
              );
              const shownModels = profileModels.slice(0, 6);
              const hiddenCount = profileModels.length - shownModels.length;
              return html`
                <section
                  class="card stack provider-card"
                  key=${profile.id}
                  data-profile-id=${profile.id}
                >
                  <div class="row-between">
                    <div class="provider-heading">
                      <h2>${profile.name || "بدون نام"}</h2>
                      <span class="muted provider-url" dir="ltr">
                        ${profile.base_url}
                      </span>
                    </div>
                    <div class="row">
                      <span
                        class="badge ${profile.relay_enabled ? "ok" : ""}"
                      >
                        ${profile.relay_enabled ? "رله فعال" : "مستقیم"}
                      </span>
                      <span
                        class="badge ${missingKeys.length ? "failed" : "ok"}"
                      >
                        ${missingKeys.length ? "کلید ناقص" : "کلیدها آماده"}
                      </span>
                    </div>
                  </div>
                  <div class="provider-meta">
                    <span>${faNumber(profileModels.length)} مدل</span>
                    <span>${faNumber(keyNames.length)} کلید API</span>
                    ${keyNames.length > 1
                      ? html`<span>چرخشی با جایگزینی خودکار</span>`
                      : null}
                    ${profile.default_model
                      ? html`
                          <span>
                            پیش‌فرض:
                            <span dir="ltr">${profile.default_model}</span>
                          </span>
                        `
                      : null}
                  </div>
                  ${profileModels.length > 0
                    ? html`
                        <div class="row provider-models">
                          ${shownModels.map(
                            (id) => html`
                              <span
                                class="chip provider-model-chip"
                                key=${id}
                                dir="ltr"
                              >
                                ${id}
                              </span>
                            `,
                          )}
                          ${hiddenCount > 0
                            ? html`
                                <span class="chip">
                                  +${faNumber(hiddenCount)} مدل دیگر
                                </span>
                              `
                            : null}
                        </div>
                      `
                    : null}
                  ${missingKeys.length > 0
                    ? html`
                        <div class="warn-box">
                          ${faNumber(missingKeys.length)} کلید از
                          ${faNumber(keyNames.length)} کلید در Keystore ذخیره
                          نشده است. برای وارد کردن دوبارهٔ آن، پروفایل را ویرایش
                          کنید.
                        </div>
                      `
                    : null}
                  <div class="provider-actions">
                    <button
                      type="button"
                      class="btn btn-small btn-primary"
                      disabled=${!!busy}
                      onClick=${() => openEditProfile(profile)}
                    >
                      تنظیمات
                    </button>
                    <button
                      type="button"
                      class="btn btn-small btn-danger"
                      disabled=${!!busy}
                      onClick=${() => removeProfile(profile)}
                    >
                      ${busy === "delete:" + profile.id
                        ? "در حال حذف…"
                        : "حذف"}
                    </button>
                  </div>
                </section>
              `;
            })}

        ${!loading && profiles.length === 0 && providerReady
          ? html`
              <div class="card">
                <p class="muted">
                  هنوز پروفایلی ثبت نشده است. با «افزودن پروفایل» اولین
                  ارائه‌دهنده را بسازید.
                </p>
              </div>
            `
          : null}
      </div>

      <section class="card stack provider-relay" data-section="relay">
        <div class="row-between">
          <h2>رلهٔ سراسری درخواست‌ها</h2>
          <span class="badge ${relayUrl ? "ok" : ""}">
            ${relayUrl ? "تنظیم‌شده" : "تنظیم‌نشده"}
          </span>
        </div>
        <p class="muted">
          اگر یک Worker یا سرور واسط دارید، آدرسش را اینجا ذخیره کنید و در هر
          پروفایل گزینهٔ «عبور از رله» را روشن کنید. درخواست‌های رله‌شده سربرگ‌های
          <code dir="ltr">x-relay-target</code> و
          <code dir="ltr">x-relay-path</code> را همراه دارند.
        </p>
        <div class="field provider-relay-field">
          <label for="provider-relay-url">آدرس رله</label>
          <div class="row provider-relay-row">
            <input
              id="provider-relay-url"
              class="input grow"
              dir="ltr"
              type="url"
              placeholder="https://relay.example.workers.dev"
              aria-label="آدرس رله"
              value=${relayDraft}
              disabled=${!!busy || !providerReady}
              onInput=${(event) => setRelayDraft(event.currentTarget.value)}
            />
            <button
              type="button"
              class="btn btn-primary"
              disabled=${!!busy || !providerReady}
              onClick=${saveRelay}
            >
              ${busy === "relay" ? "در حال ذخیره…" : "ذخیرهٔ آدرس رله"}
            </button>
          </div>
          <span class="hint">
            خالی گذاشتن و ذخیره، رله را برای همهٔ پروفایل‌ها غیرفعال می‌کند.
            Zen proxy همیشه مستقیم می‌ماند.
          </span>
        </div>
      </section>

      ${profileModal
        ? html`
            <${ProviderProfileModal}
              key=${profileModal.key}
              profile=${profileModal.profile}
              relayUrl=${relayUrl}
              runTool=${runTool}
              onClose=${closeModal}
              onSaved=${handleSaved}
              onDelete=${removeProfile}
            />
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
/* App shell                                                           */
/* ------------------------------------------------------------------ */

const TABS = [
  ["chat", "چت", "chat"],
  ["store", "فروشگاه", "store"],
  ["assistant", "دستیار", "assistant"],
];

function App() {
  const [page, setPage] = useState("chat");
  const [agentMode, setAgentMode] = useState("chat");
  const [drawer, setDrawer] = useState("");
  const [toolSection, setToolSection] = useState("sessions");
  const [sessions, setSessions] = useState(loadSessions);
  const [activeSessions, setActiveSessions] = useState(loadActiveSessions);
  const [skills, setSkills] = useState(loadSkills);
  const [renameId, setRenameId] = useState("");
  const [renameValue, setRenameValue] = useState("");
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
  const confirmDialog = useConfirm();
  const initialReloadRef = useRef(null);

  useEffect(() => {
    writeStoredJson(SESSIONS_KEY, sessions);
  }, [sessions]);

  useEffect(() => {
    writeStoredJson(ACTIVE_SESSIONS_KEY, activeSessions);
  }, [activeSessions]);

  useEffect(() => {
    writeStoredJson(SKILLS_KEY, skills);
  }, [skills]);

  useEffect(() => {
    if (!drawer) return undefined;
    const onKeyDown = (event) => {
      if (event.key !== "Escape") return;
      if (
        event.target &&
        ["INPUT", "TEXTAREA", "SELECT"].includes(event.target.tagName)
      ) {
        return;
      }
      setDrawer("");
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [drawer]);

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

  const sessionsFor = (mode) =>
    sessions.filter((session) => session.mode === mode);

  const sessionFor = (mode) => {
    const list = sessionsFor(mode);
    return (
      list.find((session) => session.id === activeSessions[mode]) ||
      list[0] ||
      null
    );
  };

  const openPage = (target) => {
    setPage(target);
    if (target === "chat" || target === "assistant") setAgentMode(target);
    setDrawer("");
  };

  const selectTab = (tab) => {
    setPage(tab);
    if (tab === "chat" || tab === "assistant") setAgentMode(tab);
    setDrawer("");
  };

  const updateSessionMessages = useCallback((sessionId, messages) => {
    setSessions((previous) =>
      previous.map((session) => {
        if (session.id !== sessionId) return session;
        let title = session.title;
        if (title === SESSION_TITLE) {
          const firstUser = messages.find(
            (message) =>
              message.role === "user" && String(message.content || "").trim(),
          );
          if (firstUser) {
            title = String(firstUser.content)
              .trim()
              .replace(/\s+/g, " ")
              .slice(0, 48);
          }
        }
        return { ...session, title, messages, updatedAt: Date.now() };
      }),
    );
  }, []);

  const createSession = (mode) => {
    const fresh = makeDefaultSession(mode);
    setSessions((previous) => [fresh, ...previous]);
    setActiveSessions((previous) => ({ ...previous, [mode]: fresh.id }));
    setAgentMode(mode);
    setPage(mode);
    setDrawer("");
    setRenameId("");
  };

  const openSession = (mode, sessionId) => {
    setActiveSessions((previous) => ({ ...previous, [mode]: sessionId }));
    setAgentMode(mode);
    setPage(mode);
    setDrawer("");
    setRenameId("");
  };

  const beginRename = (session) => {
    setRenameId(session.id);
    setRenameValue(session.title);
  };

  const cancelRename = () => {
    setRenameId("");
    setRenameValue("");
  };

  const commitRename = (sessionId) => {
    const title = renameValue.trim();
    if (!title) return;
    setSessions((previous) =>
      previous.map((session) =>
        session.id === sessionId
          ? { ...session, title, updatedAt: Date.now() }
          : session,
      ),
    );
    cancelRename();
  };

  const deleteSession = async (session) => {
    const approved = await confirmDialog.confirm(
      "نشست «" + session.title + "» حذف شود؟",
    );
    if (!approved) return;
    let next = sessions.filter((item) => item.id !== session.id);
    if (!next.some((item) => item.mode === session.mode)) {
      next = [...next, makeDefaultSession(session.mode)];
    }
    setSessions(next);
    if (activeSessions[session.mode] === session.id) {
      const fallback = next.find((item) => item.mode === session.mode);
      setActiveSessions((previous) => ({
        ...previous,
        [session.mode]: fallback ? fallback.id : "",
      }));
    }
    if (renameId === session.id) cancelRename();
  };

  const addSkill = (scope, name, content) => {
    setSkills((previous) => [
      ...previous,
      {
        id: uniqueId("skill"),
        scope,
        name: name.trim(),
        content: content.trim(),
        enabled: true,
        updatedAt: Date.now(),
      },
    ]);
  };

  const updateSkill = (id, patch) => {
    setSkills((previous) =>
      previous.map((skill) =>
        skill.id === id
          ? { ...skill, ...patch, updatedAt: Date.now() }
          : skill,
      ),
    );
  };

  const removeSkill = (id) => {
    setSkills((previous) => previous.filter((skill) => skill.id !== id));
  };

  const drawerSessions = sessionsFor(agentMode);
  const drawerActiveSession = sessionFor(agentMode);
  // Both chat panes stay mounted so an in-flight model request (and its
  // "busy" state) survives a trip to another page; the inactive pane is
  // hidden instead of being unmounted, because unmounting aborts the request.
  const chatPanes = ["chat", "assistant"].map((chatMode) => {
    const chatSession = sessionFor(chatMode);
    if (!chatSession) return null;
    return html`<${ChatPage}
      key=${chatMode}
      mode=${chatMode}
      session=${chatSession}
      hidden=${page !== chatMode}
      skills=${skills.filter(
        (skill) => skill.scope === chatMode && skill.enabled !== false,
      )}
      model=${model}
      models=${models}
      onModel=${selectModel}
      onMessagesChange=${updateSessionMessages}
    />`;
  });

  return html`
    <div class="app">
      <header class="app-header">
        <button
          type="button"
          class="icon-btn"
          aria-label="باز کردن منو"
          aria-expanded=${drawer === "menu" ? "true" : "false"}
          onClick=${() => setDrawer(drawer === "menu" ? "" : "menu")}
        >
          <${Icon} name="menu" size=${22} />
        </button>

        <nav class="header-tabs" aria-label="بخش‌های اصلی">
          ${TABS.map(
            ([id, label, icon]) => html`
              <button
                key=${id}
                type="button"
                class=${"header-tab" + (page === id ? " active" : "")}
                aria-current=${page === id ? "page" : "false"}
                onClick=${() => selectTab(id)}
              >
                <${Icon} name=${icon} size=${16} className="tab-icon" />
                <span>${label}</span>
              </button>
            `,
          )}
        </nav>

        <button
          type="button"
          class="icon-btn"
          aria-label="باز کردن ابزارها"
          aria-expanded=${drawer === "tools" ? "true" : "false"}
          onClick=${() => setDrawer(drawer === "tools" ? "" : "tools")}
        >
          <${Icon} name="more" size=${22} />
        </button>
      </header>

      <main class="main">
        ${chatPanes}
        ${page === "store"
          ? html`<${StorePage} run=${runner.run} onStatus=${refreshHealth} />`
          : null}
        ${page === "files" ? html`<${FilesPage} />` : null}
        ${page === "provider"
          ? html`<${ProvidersPage}
              key="provider"
              onRefreshModels=${refreshModels}
            />`
          : null}
        ${page === "plugins"
          ? html`<${PluginsPage}
              key="plugins"
              onRefreshModels=${refreshModels}
            />`
          : null}
        ${page === "skills"
          ? html`<${SkillsPage}
              skills=${skills}
              onAdd=${addSkill}
              onUpdate=${updateSkill}
              onRemove=${removeSkill}
            />`
          : null}
        ${page === "packages" ? html`<${PackagesPage} />` : null}
        ${page === "logs" ? html`<${LogsPage} key="logs" />` : null}
        ${page === "mcp" ? html`<${McpPage} key="mcp" />` : null}
        ${page === "settings"
          ? html`<${SettingsPage}
              model=${model}
              models=${models}
              onModel=${selectModel}
              onOpenPackages=${() => openPage("packages")}
            />`
          : null}
      </main>

      ${drawer === "menu"
        ? html`
            <div class="drawer-layer">
              <button
                type="button"
                class="drawer-backdrop"
                aria-label="بستن منو"
                onClick=${() => setDrawer("")}
              ></button>
              <aside
                class="drawer drawer-right"
                role="dialog"
                aria-modal="true"
                aria-label="منوی اصلی"
              >
                <div class="drawer-head">
                  <div class="brand">
                    <span class="brand-mark" aria-hidden="true">ف</span>
                    <span class="brand-text">
                      <strong>دستیار فروشگاه</strong>
                      <small>${health.text}</small>
                    </span>
                  </div>
                  <span
                    class=${"health-pill " + health.state}
                    aria-label="وضعیت موتور"
                  >
                    ${health.state === "ok"
                      ? "متصل"
                      : health.state === "loading"
                        ? "بررسی"
                        : "خطا"}
                  </span>
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label="بستن منو"
                    onClick=${() => setDrawer("")}
                  >
                    <${Icon} name="close" size=${20} />
                  </button>
                </div>
                <div class="drawer-body">
                  <nav class="menu-list" aria-label="منوی برنامه">
                    <button
                      type="button"
                      class="menu-item"
                      onClick=${() => openPage("provider")}
                    >
                      <${Icon} name="server" size=${19} />
                      <span>ارائه‌دهندگان</span>
                      <${Icon}
                        name="chevron-left"
                        size=${16}
                        className="menu-chevron"
                      />
                    </button>
                    <button
                      type="button"
                      class="menu-item"
                      onClick=${() => openPage("plugins")}
                    >
                      <${Icon} name="plugins" size=${19} />
                      <span>پلاگین‌ها</span>
                      <${Icon}
                        name="chevron-left"
                        size=${16}
                        className="menu-chevron"
                      />
                    </button>
                    <button
                      type="button"
                      class="menu-item"
                      onClick=${() => openPage("skills")}
                    >
                      <${Icon} name="skills" size=${19} />
                      <span>اسکیل‌ها</span>
                      <${Icon}
                        name="chevron-left"
                        size=${16}
                        className="menu-chevron"
                      />
                    </button>
                    <button
                      type="button"
                      class="menu-item"
                      onClick=${() => openPage("mcp")}
                    >
                      <${Icon} name="mcp" size=${19} />
                      <span>MCP</span>
                      <${Icon}
                        name="chevron-left"
                        size=${16}
                        className="menu-chevron"
                      />
                    </button>
                    <button
                      type="button"
                      class="menu-item"
                      onClick=${() => openPage("logs")}
                    >
                      <${Icon} name="activity" size=${19} />
                      <span>لاگ‌ها</span>
                      <${Icon}
                        name="chevron-left"
                        size=${16}
                        className="menu-chevron"
                      />
                    </button>
                  </nav>
                </div>
                <div class="drawer-foot">
                  <button
                    type="button"
                    class="menu-item"
                    onClick=${() => openPage("settings")}
                  >
                    <${Icon} name="settings" size=${19} />
                    <span>تنظیمات</span>
                    <${Icon}
                      name="chevron-left"
                      size=${16}
                      className="menu-chevron"
                    />
                  </button>
                </div>
              </aside>
            </div>
          `
        : null}
      ${drawer === "tools"
        ? html`
            <div class="drawer-layer">
              <button
                type="button"
                class="drawer-backdrop"
                aria-label="بستن ابزارها"
                onClick=${() => setDrawer("")}
              ></button>
              <aside
                class="drawer drawer-left"
                role="dialog"
                aria-modal="true"
                aria-label="ابزارها"
              >
                <div class="drawer-head">
                  <div class="drawer-heading">
                    <strong class="drawer-title">ابزارها</strong>
                    <span class="muted small">
                      نشست‌های بخش «${(AGENT_MODES[agentMode] || AGENT_MODES.chat).label}»
                    </span>
                  </div>
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label="بستن ابزارها"
                    onClick=${() => setDrawer("")}
                  >
                    <${Icon} name="close" size=${20} />
                  </button>
                </div>
                <div class="drawer-body">
                  <section class="drawer-section">
                    <button
                      type="button"
                      class="section-head"
                      aria-expanded=${toolSection === "sessions"
                        ? "true"
                        : "false"}
                      onClick=${() =>
                        setToolSection(
                          toolSection === "sessions" ? "" : "sessions",
                        )}
                    >
                      <${Icon} name="sessions" size=${18} />
                      <span>نشست‌ها</span>
                      <span class="count-chip">
                        ${faNumber(drawerSessions.length)}
                      </span>
                      <${Icon} name="chevron-down" size=${17} className="chev" />
                    </button>
                    ${toolSection === "sessions"
                      ? html`
                          <div class="section-body">
                            <button
                              type="button"
                              class="btn btn-primary btn-small btn-block"
                              onClick=${() => createSession(agentMode)}
                            >
                              <${Icon} name="plus" size=${16} /> نشست جدید
                            </button>
                            <p class="drawer-note">
                              نشست‌های این بخش جدا از بخش
                              ${agentMode === "chat" ? "«دستیار»" : "«چت»"}
                              ذخیره می‌شوند.
                            </p>
                            <div class="session-list">
                              ${drawerSessions.length === 0
                                ? html`<div class="empty">
                                    هنوز نشستی وجود ندارد.
                                  </div>`
                                : drawerSessions.map(
                                    (session) => html`
                                      <div
                                        key=${session.id}
                                        class=${"session-row" +
                                        (drawerActiveSession &&
                                        drawerActiveSession.id === session.id
                                          ? " active"
                                          : "")}
                                      >
                                        ${renameId === session.id
                                          ? html`
                                              <div class="session-rename grow">
                                                <input
                                                  class="input"
                                                  autocomplete="off"
                                                  autoFocus=${true}
                                                  aria-label="نام نشست"
                                                  value=${renameValue}
                                                  onInput=${(event) =>
                                                    setRenameValue(
                                                      event.currentTarget.value,
                                                    )}
                                                  onKeyDown=${(event) => {
                                                    if (event.key === "Enter") {
                                                      event.preventDefault();
                                                      commitRename(session.id);
                                                    }
                                                    if (event.key === "Escape") {
                                                      event.preventDefault();
                                                      event.stopPropagation();
                                                      cancelRename();
                                                    }
                                                  }}
                                                />
                                                <button
                                                  type="button"
                                                  class="mini-icon-btn"
                                                  aria-label="ذخیرهٔ نام نشست"
                                                  title="ذخیره"
                                                  onClick=${() =>
                                                    commitRename(session.id)}
                                                >
                                                  <${Icon}
                                                    name="check"
                                                    size=${17}
                                                  />
                                                </button>
                                                <button
                                                  type="button"
                                                  class="mini-icon-btn"
                                                  aria-label="لغو ویرایش نام"
                                                  title="لغو"
                                                  onClick=${cancelRename}
                                                >
                                                  <${Icon}
                                                    name="close"
                                                    size=${17}
                                                  />
                                                </button>
                                              </div>
                                            `
                                          : html`
                                              <button
                                                type="button"
                                                class="session-open"
                                                title=${session.title}
                                                aria-current=${drawerActiveSession &&
                                                drawerActiveSession.id ===
                                                  session.id
                                                  ? "true"
                                                  : "false"}
                                                onClick=${() =>
                                                  openSession(
                                                    session.mode,
                                                    session.id,
                                                  )}
                                              >
                                                <span class="session-title">
                                                  ${session.title}
                                                </span>
                                                <span class="session-meta">
                                                  ${faNumber(
                                                    session.messages.length,
                                                  )}
                                                  پیام
                                                </span>
                                              </button>
                                              <div class="session-actions">
                                                <button
                                                  type="button"
                                                  class="mini-icon-btn"
                                                  aria-label=${"ویرایش نام " +
                                                  session.title}
                                                  title="ویرایش نام"
                                                  onClick=${() =>
                                                    beginRename(session)}
                                                >
                                                  <${Icon}
                                                    name="pencil"
                                                    size=${16}
                                                  />
                                                </button>
                                                <button
                                                  type="button"
                                                  class="mini-icon-btn danger"
                                                  aria-label=${"حذف " +
                                                  session.title}
                                                  title="حذف نشست"
                                                  onClick=${() =>
                                                    deleteSession(session)}
                                                >
                                                  <${Icon}
                                                    name="trash"
                                                    size=${16}
                                                  />
                                                </button>
                                              </div>
                                            `}
                                      </div>
                                    `,
                                  )}
                            </div>
                          </div>
                        `
                      : null}
                  </section>

                  <section class="drawer-section">
                    <button
                      type="button"
                      class="section-head"
                      aria-expanded=${toolSection === "files"
                        ? "true"
                        : "false"}
                      onClick=${() =>
                        setToolSection(
                          toolSection === "files" ? "" : "files",
                        )}
                    >
                      <${Icon} name="folder" size=${18} />
                      <span>مدیریت فایل</span>
                      <${Icon} name="chevron-down" size=${17} className="chev" />
                    </button>
                    ${toolSection === "files"
                      ? html`
                          <div class="section-body">
                            <p class="drawer-note">
                              مرور، ویرایش، ساخت، جستجو و انتقال فایل‌های
                              workspace برنامه.
                            </p>
                            <button
                              type="button"
                              class="btn btn-primary btn-small btn-block"
                              onClick=${() => openPage("files")}
                            >
                              <${Icon} name="file" size=${16} /> باز کردن مدیریت
                              فایل
                            </button>
                            <p class="drawer-note">
                              این بخش از پلاگین
                              <code dir="ltr">tool-fs</code> استفاده می‌کند؛ باید
                              نصب و فعال باشد.
                            </p>
                          </div>
                        `
                      : null}
                  </section>
                </div>
              </aside>
            </div>
          `
        : null}

      ${confirmDialog.pending
        ? html`<${ConfirmDialog}
            message=${confirmDialog.pending}
            onDecide=${confirmDialog.decide}
          />`
        : null}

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
