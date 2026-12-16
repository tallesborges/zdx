// Small Markdown renderer for untrusted model answers.
// Every character of the source is escaped; only the tags built here reach
// the page. No raw HTML, no images or other resources loaded on render, and
// links only for http(s) and mailto. Text keeps its source offsets so judge
// quote marks (offsets into the saved answer) land on the rendered text.

export function escapeHtml(text) {
  return String(text ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

const SAFE_URL = /^(https?:\/\/|mailto:)/i;
const LIST_RE = /^(\s*)([-*+]|\d{1,9}[.)])(\s+|$)(.*)$/;
const FENCE_RE = /^(\s{0,3})(`{3,}|~{3,})(.*)$/;
const HEADING_RE = /^( {0,3})(#{1,6})(?=[ \t]|$)[ \t]*/;
const HR_RE = /^ {0,3}([-*_])([ \t]*\1){2,}[ \t]*$/;
const QUOTE_RE = /^( {0,3}>[ ]?)/;

function isTableSep(t) {
  return /^[\s|:-]+$/.test(t) && t.includes("-") && t.includes("|");
}

function indentOf(t) {
  return t.length - t.trimStart().length;
}

// marks: [{ a, b, cls, i }] sorted by a, not overlapping.
function makeEmitter(marks) {
  return (text, from) => {
    if (!marks.length) return escapeHtml(text);
    const end = from + text.length;
    let out = "";
    let pos = 0;
    for (const m of marks) {
      if (m.b <= from + pos) continue;
      if (m.a >= end) break;
      const s = Math.max(m.a, from + pos) - from;
      const e = Math.min(m.b, end) - from;
      if (s > pos) out += escapeHtml(text.slice(pos, s));
      out += `<mark class="${escapeHtml(m.cls)}" data-mark="${m.i}">${escapeHtml(text.slice(s, e))}</mark>`;
      pos = e;
    }
    return out + escapeHtml(text.slice(pos));
  };
}

function codeSpanEnd(t, i) {
  let n = 0;
  while (t[i + n] === "`") n += 1;
  let j = i + n;
  while (j < t.length) {
    const close = t.indexOf("`".repeat(n), j);
    if (close === -1) return null;
    let m = 0;
    while (t[close + m] === "`") m += 1;
    if (m === n) return { n, close };
    j = close + m;
  }
  return null;
}

function findClose(t, delim, from) {
  for (let j = from + 1; j <= t.length - delim.length; j += 1) {
    if (t[j] === "\\") {
      j += 1;
      continue;
    }
    if (t[j] === "`") {
      const span = codeSpanEnd(t, j);
      if (span) {
        j = span.close + span.n - 1;
        continue;
      }
    }
    if (t.startsWith(delim, j) && !/\s/.test(t[j - 1])) {
      if (delim.length === 1 && t[j + 1] === delim) {
        j += 1;
        continue;
      }
      if (delim[0] === "_" && /[A-Za-z0-9]/.test(t[j + delim.length] ?? "")) continue;
      return j;
    }
  }
  return -1;
}

function parseLink(t, i) {
  let depth = 0;
  let j = i;
  for (; j < t.length; j += 1) {
    if (t[j] === "\\") {
      j += 1;
      continue;
    }
    if (t[j] === "`") {
      const span = codeSpanEnd(t, j);
      if (span) {
        j = span.close + span.n - 1;
        continue;
      }
    }
    if (t[j] === "[") depth += 1;
    else if (t[j] === "]") {
      depth -= 1;
      if (depth === 0) break;
    }
  }
  if (depth !== 0 || t[j + 1] !== "(") return null;
  let k = j + 2;
  let parens = 1;
  for (; k < t.length; k += 1) {
    if (t[k] === "(") parens += 1;
    else if (t[k] === ")") {
      parens -= 1;
      if (parens === 0) break;
    }
  }
  if (parens !== 0) return null;
  let target = t.slice(j + 2, k).trim();
  const titled = /^(\S+)\s+(".*"|'.*')$/.exec(target);
  if (titled) target = titled[1];
  if (target.startsWith("<") && target.endsWith(">")) target = target.slice(1, -1);
  return { textStart: i + 1, textEnd: j, url: target, end: k + 1 };
}

function anchor(url, inner) {
  return `<a href="${escapeHtml(url)}" target="_blank" rel="noopener noreferrer nofollow" referrerpolicy="no-referrer">${inner}</a>`;
}

function inline(t, o, emit, depth = 0) {
  let out = "";
  let i = 0;
  let plain = 0;
  const flush = (to) => {
    if (to > plain) out += emit(t.slice(plain, to), o + plain);
  };
  const jump = (to) => {
    i = to;
    plain = to;
  };

  while (i < t.length) {
    const c = t[i];
    if (c === "\\" && /[\\`*_{}[\]()#+\-.!|~<>]/.test(t[i + 1] ?? "")) {
      flush(i);
      out += emit(t[i + 1], o + i + 1);
      jump(i + 2);
      continue;
    }
    if (c === "`") {
      const span = codeSpanEnd(t, i);
      if (span) {
        flush(i);
        let s = i + span.n;
        let e = span.close;
        if (e - s >= 2 && t[s] === " " && t[e - 1] === " ") {
          s += 1;
          e -= 1;
        }
        out += `<code>${emit(t.slice(s, e), o + s)}</code>`;
        jump(span.close + span.n);
        continue;
      }
      while (t[i] === "`") i += 1;
      continue;
    }
    if (depth < 6 && (c === "*" || c === "_" || c === "~")) {
      const dbl = t[i + 1] === c;
      if (c === "~" && !dbl) {
        i += 1;
        continue;
      }
      const delim = dbl ? c + c : c;
      const inner = i + delim.length;
      const leftOk = c !== "_" || i === 0 || !/[A-Za-z0-9]/.test(t[i - 1]);
      if (inner < t.length && !/\s/.test(t[inner]) && leftOk) {
        const close = findClose(t, delim, inner);
        if (close !== -1) {
          flush(i);
          const tag = c === "~" ? "del" : dbl ? "strong" : "em";
          out += `<${tag}>${inline(t.slice(inner, close), o + inner, emit, depth + 1)}</${tag}>`;
          jump(close + delim.length);
          continue;
        }
      }
      i += delim.length;
      continue;
    }
    if ((c === "[" || (c === "!" && t[i + 1] === "[")) && depth < 6) {
      const image = c === "!";
      const link = parseLink(t, image ? i + 1 : i);
      if (link) {
        flush(i);
        const label = inline(t.slice(link.textStart, link.textEnd), o + link.textStart, emit, depth + 1);
        const shown = image ? `<span class="md-muted">image:</span> ${label || escapeHtml(link.url)}` : label;
        out += SAFE_URL.test(link.url)
          ? anchor(link.url, shown)
          : `<span class="md-link-off" title="${escapeHtml(link.url)}">${shown}</span>`;
        jump(link.end);
        continue;
      }
    }
    if (c === "<") {
      const m = /^<((?:https?:\/\/|mailto:)[^\s<>]+)>/i.exec(t.slice(i));
      if (m) {
        flush(i);
        out += anchor(m[1], emit(m[1], o + i + 1));
        jump(i + m[0].length);
        continue;
      }
    }
    if ((c === "h" || c === "H") && (i === 0 || /[\s(]/.test(t[i - 1]))) {
      const m = /^https?:\/\/[^\s<>()]*[^\s<>().,;:!?'"*_`]/i.exec(t.slice(i));
      if (m) {
        flush(i);
        out += anchor(m[0], emit(m[0], o + i));
        jump(i + m[0].length);
        continue;
      }
    }
    i += 1;
  }
  flush(t.length);
  return out;
}

function splitCells(line) {
  let s = 0;
  let e = line.t.length;
  while (s < e && /\s/.test(line.t[s])) s += 1;
  while (e > s && /\s/.test(line.t[e - 1])) e -= 1;
  if (line.t[s] === "|") s += 1;
  if (e > s && line.t[e - 1] === "|" && line.t[e - 2] !== "\\") e -= 1;
  const cells = [];
  let start = s;
  for (let j = s; j <= e; j += 1) {
    if (j < e && line.t[j] === "\\") {
      j += 1;
      continue;
    }
    if (j < e && line.t[j] === "`") {
      const span = codeSpanEnd(line.t, j);
      if (span && span.close < e) {
        j = span.close + span.n - 1;
        continue;
      }
    }
    if (j === e || line.t[j] === "|") {
      let a = start;
      let b = j;
      while (a < b && /\s/.test(line.t[a])) a += 1;
      while (b > a && /\s/.test(line.t[b - 1])) b -= 1;
      cells.push({ t: line.t.slice(a, b), o: line.o + a });
      start = j + 1;
    }
  }
  return cells;
}

function startsBlock(L, k) {
  const t = L[k].t;
  return (
    FENCE_RE.test(t) ||
    HEADING_RE.test(t) ||
    HR_RE.test(t) ||
    QUOTE_RE.test(t) ||
    (LIST_RE.test(t) && LIST_RE.exec(t)[4].trim() !== "") ||
    (t.includes("|") && k + 1 < L.length && isTableSep(L[k + 1].t))
  );
}

function parseList(L, k, emit, depth) {
  const first = LIST_RE.exec(L[k].t);
  const base = first[1].length;
  const ordered = /\d/.test(first[2]);
  const items = [];
  let j = k;
  while (j < L.length) {
    const m = LIST_RE.exec(L[j].t);
    if (!m || m[1].length !== base || /\d/.test(m[2]) !== ordered) break;
    const contentIndent = m[1].length + m[2].length + Math.min(Math.max(m[3].length, 1), 4);
    const lines = [{ t: m[4], o: L[j].o + m[1].length + m[2].length + m[3].length }];
    j += 1;
    while (j < L.length) {
      const line = L[j];
      if (!line.t.trim()) {
        let n = j + 1;
        while (n < L.length && !L[n].t.trim()) n += 1;
        if (n < L.length && indentOf(L[n].t) > base) {
          lines.push({ t: "", o: line.o });
          j += 1;
          continue;
        }
        break;
      }
      const ind = indentOf(line.t);
      if (ind > base) {
        const strip = Math.min(ind, contentIndent);
        lines.push({ t: line.t.slice(strip), o: line.o + strip });
        j += 1;
        continue;
      }
      if (startsBlock(L, j) || LIST_RE.test(line.t)) break;
      lines.push({ t: line.t.slice(ind), o: line.o + ind });
      j += 1;
    }
    items.push(lines);
    let n = j;
    while (n < L.length && !L[n].t.trim()) n += 1;
    if (n !== j && n < L.length) {
      const next = LIST_RE.exec(L[n].t);
      if (next && next[1].length === base && /\d/.test(next[2]) === ordered) j = n;
    }
  }
  const start = ordered ? parseInt(first[2], 10) : 1;
  const tag = ordered ? "ol" : "ul";
  const body = items
    .map((lines) => {
      let html = blocks(lines, emit, depth + 1);
      // Tight items (no blank line inside) show their first paragraph inline.
      if (!lines.some((l) => !l.t.trim())) html = html.replace(/^<p>((?:(?!<\/p>)[\s\S])*)<\/p>/, "$1");
      return `<li>${html}</li>`;
    })
    .join("");
  return { html: `<${tag}${ordered && start !== 1 ? ` start="${start}"` : ""}>${body}</${tag}>`, next: j };
}

function blocks(L, emit, depth = 0) {
  let out = "";
  let k = 0;
  while (k < L.length) {
    const { t, o } = L[k];
    if (!t.trim()) {
      k += 1;
      continue;
    }

    let m = FENCE_RE.exec(t);
    if (m) {
      const indent = m[1].length;
      const fence = m[2];
      const closeRe = new RegExp(`^\\s{0,3}${fence[0] === "`" ? "`" : "~"}{${fence.length},}\\s*$`);
      let j = k + 1;
      const body = [];
      while (j < L.length && !closeRe.test(L[j].t)) {
        const strip = Math.min(indent, indentOf(L[j].t));
        body.push(emit(L[j].t.slice(strip), L[j].o + strip));
        j += 1;
      }
      const lang = m[3].trim().split(/\s+/)[0];
      out += `<pre class="md-pre"${lang ? ` data-lang="${escapeHtml(lang)}"` : ""}><code>${body.join("\n")}</code></pre>`;
      k = j < L.length ? j + 1 : j;
      continue;
    }

    m = HEADING_RE.exec(t);
    if (m) {
      let end = t.length;
      const closing = /[ \t]+#+[ \t]*$|[ \t]+$/.exec(t.slice(m[0].length));
      if (closing) end = m[0].length + closing.index;
      const level = m[2].length;
      out += `<h${level}>${inline(t.slice(m[0].length, end), o + m[0].length, emit)}</h${level}>`;
      k += 1;
      continue;
    }

    if (HR_RE.test(t)) {
      out += "<hr>";
      k += 1;
      continue;
    }

    if (QUOTE_RE.test(t) && depth < 8) {
      const inner = [];
      while (k < L.length && QUOTE_RE.test(L[k].t)) {
        const p = QUOTE_RE.exec(L[k].t)[1].length;
        inner.push({ t: L[k].t.slice(p), o: L[k].o + p });
        k += 1;
      }
      out += `<blockquote>${blocks(inner, emit, depth + 1)}</blockquote>`;
      continue;
    }

    if (LIST_RE.test(t) && depth < 8) {
      const list = parseList(L, k, emit, depth);
      out += list.html;
      k = list.next;
      continue;
    }

    if (t.includes("|") && k + 1 < L.length && isTableSep(L[k + 1].t)) {
      const head = splitCells(L[k]);
      const aligns = splitCells(L[k + 1]).map((c) =>
        c.t.startsWith(":") && c.t.endsWith(":") ? "center" : c.t.endsWith(":") ? "right" : c.t.startsWith(":") ? "left" : "",
      );
      const cell = (tag, c, idx) =>
        `<${tag}${aligns[idx] ? ` style="text-align:${aligns[idx]}"` : ""}>${c ? inline(c.t, c.o, emit) : ""}</${tag}>`;
      let html = `<thead><tr>${head.map((c, idx) => cell("th", c, idx)).join("")}</tr></thead><tbody>`;
      k += 2;
      while (k < L.length && L[k].t.trim() && L[k].t.includes("|")) {
        const row = splitCells(L[k]);
        html += `<tr>${head.map((_, idx) => cell("td", row[idx], idx)).join("")}</tr>`;
        k += 1;
      }
      out += `<div class="md-table-wrap"><table>${html}</tbody></table></div>`;
      continue;
    }

    const para = [];
    while (k < L.length && L[k].t.trim() && (para.length === 0 || !startsBlock(L, k))) {
      const ind = indentOf(L[k].t);
      para.push(inline(L[k].t.slice(ind).replace(/\s+$/, ""), L[k].o + ind, emit));
      k += 1;
    }
    out += `<p>${para.join("<br>")}</p>`;
  }
  return out;
}

export function renderMarkdown(src, marks = []) {
  const text = String(src ?? "");
  const lines = [];
  let o = 0;
  while (o <= text.length) {
    let nl = text.indexOf("\n", o);
    if (nl === -1) nl = text.length;
    let t = text.slice(o, nl);
    if (t.endsWith("\r")) t = t.slice(0, -1);
    lines.push({ t, o });
    o = nl + 1;
  }
  return blocks(lines, makeEmitter(marks));
}
