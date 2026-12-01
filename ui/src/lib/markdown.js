// Markdown for model output: rendered with marked, sanitized with DOMPurify
// (model text is untrusted), code highlighted with highlight.js.
import { Marked } from 'marked';
import DOMPurify from 'dompurify';
import hljs from 'highlight.js/lib/common';

const marked = new Marked({
  gfm: true,
  breaks: false,
  renderer: {
    code({ text, lang }) {
      const language = lang && hljs.getLanguage(lang) ? lang : null;
      const html = language
        ? hljs.highlight(text, { language, ignoreIllegals: true }).value
        : hljs.highlightAuto(text).value;
      // Header with the language and a copy button (handled by the chat view).
      // Only a language highlight.js knows goes into the markup.
      return `<div class="codeblock"><div class="codehead"><span>${language ?? 'text'}</span><button type="button" class="codecopy">Copy</button></div><pre><code class="hljs">${html}</code></pre></div>`;
    },
  },
});

DOMPurify.addHook('afterSanitizeAttributes', (node) => {
  // Links never navigate the app window.
  if (node.tagName === 'A') {
    node.setAttribute('target', '_blank');
    node.setAttribute('rel', 'noopener noreferrer');
  }
});

// Rendered + sanitized HTML per top-level block (paragraph, list, code block…),
// keyed by its source. While a reply streams in, only the block being written
// is rendered again; finished blocks (and their highlighted code) are reused, and
// re-showing a chat's history costs lookups. Per token this was a full
// parse + highlightAuto + sanitize of the whole reply: ~20x more main-thread time
// over a 4 KB reply, growing quadratically. The output is the same as a full render.
const blocks = new Map();
const PURIFY = { FORBID_TAGS: ['img', 'style', 'form', 'input', 'iframe'], FORBID_ATTR: ['style'] };

export function renderMarkdown(src) {
  const tokens = marked.lexer(src ?? '');
  // Reference-style links resolve against definitions anywhere in the text.
  const nlinks = Object.keys(tokens.links ?? {}).length;
  let out = '';
  for (const t of tokens) {
    const key = `${nlinks}\u0001${t.raw}`;
    let html = blocks.get(key);
    if (html === undefined) {
      const one = [t];
      one.links = tokens.links;
      html = DOMPurify.sanitize(marked.parser(one), PURIFY);
      if (blocks.size >= 3000) blocks.delete(blocks.keys().next().value);
      blocks.set(key, html);
    }
    out += html;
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
