// Markdown for the lead's answers: paragraphs, headings, lists, quotes, tables,
// inline code, links and fenced code with a small highlighter. Everything is
// escaped first; links only keep http(s) targets. Streaming-safe: an unclosed
// fence renders as an open code block.

import { esc } from "./fmt";

const KW: Record<string, string> = {
  rust: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while Some None Ok Err",
  ts: "abstract as async await break case catch class const continue default delete do else enum export extends false finally for from function if implements import in instanceof interface let new null of private protected public readonly return static super switch this throw true try type typeof undefined var void while yield",
  py: "and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return True try while with yield self",
  go: "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var nil true false",
  sh: "if then else elif fi for while do done case esac in function export local return set unset echo cd",
  c: "auto break case char const continue default do double else enum extern float for goto if int long register return short signed sizeof static struct switch typedef union unsigned void volatile while class namespace public private protected template typename virtual new delete nullptr true false bool",
  toml: "true false",
};
const ALIAS: Record<string, string> = { rs: "rust", rust: "rust", ts: "ts", tsx: "ts", typescript: "ts", js: "ts", jsx: "ts", javascript: "ts", mjs: "ts", json: "ts", py: "py", python: "py", go: "go", golang: "go", sh: "sh", bash: "sh", shell: "sh", zsh: "sh", ps1: "sh", powershell: "sh", console: "sh", c: "c", h: "c", cpp: "c", "c++": "c", java: "c", cs: "c", toml: "toml", yaml: "toml", yml: "toml", ini: "toml" };
const kwCache = new Map<string, RegExp>();

function kwRe(lang: string): RegExp | null {
  const k = ALIAS[lang.toLowerCase()] ?? "";
  if (!k) return null;
  let re = kwCache.get(k);
  if (!re) {
    re = new RegExp(`\\b(${KW[k].split(" ").join("|")})\\b`, "g");
    kwCache.set(k, re);
  }
  return re;
}

/** Highlight one code block: comments, strings, numbers, keywords. Escapes as it goes. */
export function highlight(code: string, lang = ""): string {
  const kw = kwRe(lang) ?? kwRe("rust")!;
  const hash = /^(py|python|sh|bash|shell|zsh|toml|yaml|yml|ini|ps1|powershell|console)$/i.test(lang);
  const re = hash
    ? /(#.*$|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\b\d[\d_.]*\b)/gm
    : /(\/\/.*$|\/\*[\s\S]*?\*\/|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`|'(?:[^'\\\n]|\\.){1,2}'|\b\d[\d_.]*[a-z0-9]*\b)/gm;
  const out: string[] = [];
  let last = 0;
  let m: RegExpExecArray | null;
  const words = (s: string) => esc(s).replace(kw, '<i class="k">$1</i>');
  while ((m = re.exec(code))) {
    out.push(words(code.slice(last, m.index)));
    const t = m[0];
    const cls = t.startsWith("//") || t.startsWith("/*") || t.startsWith("#") ? "c" : /^["'`]/.test(t) ? "s" : "n";
    out.push(`<i class="${cls}">${esc(t)}</i>`);
    last = m.index + t.length;
  }
  out.push(words(code.slice(last)));
  return out.join("");
}

/** Inline markdown on already-split text: code spans first, then emphasis and links. */
export function inline(s: string): string {
  const parts = s.split(/(`+[^`]*?`+)/g);
  return parts
    .map((p, i) => {
      if (i % 2 === 1 && /^`+[\s\S]*`+$/.test(p)) {
        const inner = p.replace(/^`+|`+$/g, "");
        return `<code>${esc(inner)}</code>`;
      }
      return esc(p)
        .replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noreferrer">$1</a>')
        .replace(/\*\*([^*]+)\*\*/g, "<b>$1</b>")
        .replace(/__([^_]+)__/g, "<b>$1</b>")
        .replace(/(^|[^*\w])\*([^*\s][^*]*?)\*(?=[^*\w]|$)/g, "$1<em>$2</em>")
        .replace(/(^|[^\w])_([^_\s][^_]*?)_(?=[^\w]|$)/g, "$1<em>$2</em>")
        .replace(/~~([^~]+)~~/g, "<s>$1</s>");
    })
    .join("");
}

function table(rows: string[]): string {
  const cells = (r: string) =>
    r
      .trim()
      .replace(/^\||\|$/g, "")
      .split("|")
      .map((c) => c.trim());
  const head = cells(rows[0]);
  const body = rows.slice(2).map(cells);
  return `<table class="mdt"><thead><tr>${head.map((c) => `<th>${inline(c)}</th>`).join("")}</tr></thead><tbody>${body.map((r) => `<tr>${r.map((c) => `<td>${inline(c)}</td>`).join("")}</tr>`).join("")}</tbody></table>`;
}

/** Render markdown to HTML. `copy` adds a copy button to code blocks. */
export function markdown(src: string, opts: { copy?: boolean } = {}): string {
  const lines = src.replace(/\r\n/g, "\n").split("\n");
  const out: string[] = [];
  let i = 0;
  let para: string[] = [];
  const flush = () => {
    if (para.length) out.push(`<p>${inline(para.join("\n")).replace(/\n/g, "<br>")}</p>`);
    para = [];
  };
  while (i < lines.length) {
    const l = lines[i];
    const fence = l.match(/^\s*(```+|~~~+)\s*([\w+#.-]*)/);
    if (fence) {
      flush();
      const mark = fence[1];
      const lang = fence[2] ?? "";
      const body: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith(mark)) body.push(lines[i++]);
      const closed = i < lines.length;
      i++;
      const code = body.join("\n");
      out.push(
        `<div class="mdcode${closed ? "" : " open"}">${lang || opts.copy ? `<div class="mdcode-h"><span>${esc(lang)}</span>${opts.copy ? `<button class="ghost small mdcopy" data-copy>Copy</button>` : ""}</div>` : ""}<pre><code>${highlight(code, lang)}</code></pre></div>`,
      );
      continue;
    }
    if (/^\s*$/.test(l)) {
      flush();
      i++;
      continue;
    }
    const hm = l.match(/^(#{1,6})\s+(.*)$/);
    if (hm) {
      flush();
      const n = Math.min(6, hm[1].length + 2);
      out.push(`<h${n}>${inline(hm[2])}</h${n}>`);
      i++;
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(l)) {
      flush();
      out.push("<hr>");
      i++;
      continue;
    }
    if (/^\s*\|.*\|\s*$/.test(l) && i + 1 < lines.length && /^\s*\|?\s*:?-{2,}/.test(lines[i + 1])) {
      flush();
      const rows: string[] = [];
      while (i < lines.length && /^\s*\|.*\|\s*$|^\s*\|?\s*:?-{2,}/.test(lines[i])) rows.push(lines[i++]);
      out.push(table(rows));
      continue;
    }
    if (/^\s*>/.test(l)) {
      flush();
      const q: string[] = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) q.push(lines[i++].replace(/^\s*>\s?/, ""));
      out.push(`<blockquote>${markdown(q.join("\n"))}</blockquote>`);
      continue;
    }
    const li = l.match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/);
    if (li) {
      flush();
      const ordered = /\d/.test(li[2]);
      const items: string[] = [];
      while (i < lines.length) {
        const m = lines[i].match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/);
        if (m) {
          const task = m[3].match(/^\[([ xX~])\]\s+(.*)$/);
          items.push(task ? `<li class="task ${task[1] === " " ? "" : task[1] === "~" ? "doing" : "done"}"><i></i>${inline(task[2])}</li>` : `<li>${inline(m[3])}</li>`);
          i++;
        } else if (/^\s{2,}\S/.test(lines[i]) && items.length) {
          items[items.length - 1] = items[items.length - 1].replace(/<\/li>$/, ` ${inline(lines[i].trim())}</li>`);
          i++;
        } else break;
      }
      out.push(ordered ? `<ol>${items.join("")}</ol>` : `<ul>${items.join("")}</ul>`);
      continue;
    }
    para.push(l);
    i++;
  }
  flush();
  return out.join("");
}
