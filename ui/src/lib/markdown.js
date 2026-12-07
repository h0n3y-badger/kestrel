// Markdown for model output: rendered with marked, code highlighted with
// highlight.js. Model text is attacker-controlled (it repeats web pages, MCP
// results, files…), so:
//  - raw HTML in the markdown is never rendered: marked's `html` tokens (block
//    and inline) come out escaped, as visible text;
//  - DOMPurify still sanitizes the result as a second layer, HTML profile only
//    (no SVG/MathML), without tags and attributes that can paint over, hide or
//    imitate things (popover, hidden, style, details, dialog, buttons, forms…),
//    and only with classes the renderer itself uses;
//  - links keep only http(s)/mailto targets and get target=_blank, which the
//    app never opens (no new windows; the window can't navigate away either);
//  - code blocks' Copy buttons copy the source text kept here, never the DOM.
import { Marked } from 'marked';
import DOMPurify from 'dompurify';
import hljs from 'highlight.js/lib/common';

const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

// Source text of rendered code blocks, by the id on their Copy button. The id is a
// hash of the code, so a cached block and a re-render agree. Least recently
// rendered entries go first once there are many (partial blocks from streaming).
const codes = new Map();
const CODES_MAX = 4000;

function codeId(text) {
  // FNV-1a over UTF-16 units, plus the length.
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return `c${(h >>> 0).toString(36)}x${text.length.toString(36)}`;
}

function keepCode(id, text) {
  codes.delete(id);
  codes.set(id, text);
  if (codes.size > CODES_MAX) codes.delete(codes.keys().next().value);
}

/** The original text of the code block whose Copy button has this data-code id. */
export function codeSource(id) {
  return codes.get(id);
}

// The Copy button goes in after sanitizing (DOMPurify allows no buttons at all):
// the renderer leaves this marker, which model text can't forge without the
// per-launch nonce.
const NONCE = Array.from(crypto.getRandomValues(new Uint8Array(12)), (b) => b.toString(16).padStart(2, '0')).join('');
const COPY_MARK = new RegExp(`kestrelcopy${NONCE}(c[0-9a-z]+x[0-9a-z]+)`, 'g');

// Ids of the code blocks the block being rendered contains (cached with it).
let rendering = null;

const marked = new Marked({
  gfm: true,
  breaks: false,
  renderer: {
    code({ text, lang }) {
      const language = lang && hljs.getLanguage(lang) ? lang : null;
      const html = language
        ? hljs.highlight(text, { language, ignoreIllegals: true }).value
        : hljs.highlightAuto(text).value;
      const id = codeId(text);
      keepCode(id, text);
      rendering?.push(id);
      // Header with the language and a copy button (handled by the chat view).
      // Only a language highlight.js knows goes into the markup.
      return `<div class="codeblock"><div class="codehead"><span>${language ?? 'text'}</span>kestrelcopy${NONCE}${id}</div><pre><code class="hljs">${html}</code></pre></div>`;
    },
    // Raw HTML from the model is shown as text, never rendered.
    html({ text, block }) {
      return block ? `<p class="rawhtml">${esc(text.replace(/\n+$/, ''))}</p>` : esc(text);
    },
    // Task list boxes as text (inputs are not allowed in rendered output).
    checkbox({ checked }) {
      return checked ? '☑ ' : '☐ ';
    },
  },
});

// Classes the renderer itself produces. Anything else is dropped so rendered
// text can't borrow app styles (fixed overlays, modals…).
const OK_CLASS = /^(?:hljs(?:-[\w-]+)?|[a-z]+_+|language-[\w-]+|codeblock|codehead|rawhtml)$/;
const OK_HREF = /^(?:https?:|mailto:)/i;

DOMPurify.addHook('afterSanitizeAttributes', (node) => {
  if (node.hasAttribute?.('class')) {
    const keep = node.getAttribute('class').split(/\s+/).filter((c) => OK_CLASS.test(c));
    if (keep.length) node.setAttribute('class', keep.join(' '));
    else node.removeAttribute('class');
  }
  // Any element with a link, whatever its tag or case (SVG's <a> is lowercase).
  if (node.hasAttribute?.('xlink:href')) node.removeAttribute('xlink:href');
  if (node.hasAttribute?.('href')) {
    const href = (node.getAttribute('href') ?? '').trim();
    if (!OK_HREF.test(href)) node.removeAttribute('href');
    // Links never navigate the app window.
    node.setAttribute('target', '_blank');
    node.setAttribute('rel', 'noopener noreferrer');
  }
});

const PURIFY = {
  USE_PROFILES: { html: true },
  FORBID_TAGS: ['img', 'style', 'form', 'input', 'iframe', 'svg', 'math', 'dialog', 'button', 'select', 'textarea', 'details', 'summary', 'object', 'embed', 'video', 'audio', 'source', 'picture', 'link', 'meta', 'base', 'template', 'slot', 'label', 'option', 'fieldset', 'marquee'],
  FORBID_ATTR: ['style', 'popover', 'popovertarget', 'popovertargetaction', 'hidden', 'id', 'name', 'tabindex', 'accesskey', 'contenteditable', 'draggable', 'inert', 'autofocus', 'srcset', 'ping', 'formaction', 'action', 'for', 'form'],
  ALLOW_DATA_ATTR: false,
  ALLOW_ARIA_ATTR: false,
};

// Rendered + sanitized HTML per top-level block (paragraph, list, code block…),
// keyed by its source. While a reply streams in, only the block being written
// is rendered again; finished blocks (and their highlighted code) are reused, and
// re-showing a chat's history costs lookups. Per token this was a full
// parse + highlightAuto + sanitize of the whole reply: ~20x more main-thread time
// over a 4 KB reply, growing quadratically. The output is the same as a full render.
const blocks = new Map();

function renderBlock(t, links) {
  const one = [t];
  one.links = links;
  rendering = [];
  try {
    const html = DOMPurify.sanitize(marked.parser(one), PURIFY).replace(
      COPY_MARK,
      (_, id) => `<button type="button" class="codecopy" data-code="${id}">Copy</button>`,
    );
    return { html, ids: rendering };
  } finally {
    rendering = null;
  }
}

export function renderMarkdown(src) {
  const tokens = marked.lexer(src ?? '');
  // Reference-style links resolve against definitions anywhere in the text, so
  // the definitions are part of every block's key: another message's [x]: url
  // must not decide where this one's [x] points.
  const links = JSON.stringify(tokens.links ?? {});
  let out = '';
  for (const t of tokens) {
    const key = `${links}\u0001${t.raw}`;
    let hit = blocks.get(key);
    if (hit === undefined) {
      hit = renderBlock(t, tokens.links);
      if (blocks.size >= 3000) blocks.delete(blocks.keys().next().value);
      blocks.set(key, hit);
    } else {
      // Keep the copy text of blocks still on screen.
      for (const id of hit.ids) if (codes.has(id)) keepCode(id, codes.get(id));
    }
    out += hit.html;
  }
  return out;
}

/** Unified diff → lines with a kind for colouring. */
export function diffLines(diff) {
  return (diff ?? '').split('\n').map((l) => ({
    text: l,
    kind: l.startsWith('@@') ? 'hunk' : l.startsWith('+++') || l.startsWith('---') ? 'hunk' : l.startsWith('+') ? 'add' : l.startsWith('-') ? 'del' : '',
  }));
}
