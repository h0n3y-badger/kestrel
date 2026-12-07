// Makes invisible and look-alike characters visible in text the user has to
// judge (approval dialogs): bidi overrides/isolates can reorder what a command
// looks like, zero-width and tag characters hide text, control characters and
// odd spaces make two strings look the same. Each becomes a token like ⟨U+202E⟩.
// \n and \t are left alone (layout handles them).

// C0 (but \t \n) and DEL/C1 controls; every Unicode format char (Cf: bidi
// controls, zero-width chars, word joiner, BOM, soft hyphen, tag characters…);
// line/paragraph separators; private-use, unassigned and lone surrogates;
// spaces other than U+0020; blank fillers; variation selectors; the
// combining grapheme joiner.
const INVISIBLE = /[\x00-\x08\x0B-\x1F\x7F-\x9F\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Cs}   -   　͏ᅟᅠㅤﾠ︀-️\u{E0100}-\u{E01EF}]/gu;

export const token = (ch) => `⟨U+${ch.codePointAt(0).toString(16).toUpperCase().padStart(4, '0')}⟩`;

/**
 * Splits text into plain runs and revealed characters.
 * @returns {{parts: {text: string, hidden: boolean}[], count: number}}
 */
export function reveal(text) {
  const s = String(text ?? '');
  const parts = [];
  let count = 0;
  let last = 0;
  for (const m of s.matchAll(INVISIBLE)) {
    if (m.index > last) parts.push({ text: s.slice(last, m.index), hidden: false });
    parts.push({ text: token(m[0]), hidden: true });
    count++;
    last = m.index + m[0].length;
  }
  if (last < s.length || !parts.length) parts.push({ text: s.slice(last), hidden: false });
  return { parts, count };
}

/** The text with every invisible character replaced by its token. */
export function revealText(text) {
  return String(text ?? '').replace(INVISIBLE, token);
}

/** How many invisible characters the text has. */
export function countInvisible(text) {
  return (String(text ?? '').match(INVISIBLE) ?? []).length;
}
