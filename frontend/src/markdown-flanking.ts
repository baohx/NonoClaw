/**
 * CommonMark's emphasis flanking rules treat an emphasis closer that is
 * immediately preceded by punctuation and immediately followed by a CJK letter
 * (e.g. `）**开发`) as not right-flanking, so `**` never closes and the marker
 * stays literal in the rendered output. Inserting a zero-width space between the
 * punctuation and the marker moves the marker onto the non-punctuation side and
 * restores right-flanking; the injected ZWSP is stripped after rendering.
 */

const MATH_SPAN = /\$\$[\s\S]+?\$\$|\$[^$\n]+?\$/g;

/**
 * Insert ZWSP before `*`/`_` emphasis markers that directly follow punctuation,
 * leaving `$...$` / `$$...$$` math spans untouched (KaTeX must see exact source).
 */
export function fixCjkFlanking(content: string): string {
  const parts: string[] = [];
  let last = 0;
  for (const match of content.matchAll(MATH_SPAN)) {
    const start = match.index ?? 0;
    parts.push(fixSegment(content.slice(last, start)));
    parts.push(match[0]);
    last = start + match[0].length;
  }
  parts.push(fixSegment(content.slice(last)));
  return parts.join("");
}

function fixSegment(text: string): string {
  return text.replace(/(\p{P})([*_]+)/gu, (match, punct, marker) =>
    // `*` and `_` are themselves punctuation; don't split a marker's own run.
    punct === "*" || punct === "_"
      ? match
      : punct + "\u200b" + marker
  );
}

/**
 * Rehype plugin: strip the zero-width spaces injected by fixCjkFlanking so they
 * never reach the DOM or pollute copy/paste. Manual tree walk avoids a dependency
 * on unist-util-visit.
 */
export function stripZwsp() {
  return function stripZwspTransformer(tree: { type: string; value?: string; children?: unknown[] }) {
    const walk = (node: { type: string; value?: string; children?: unknown[] }) => {
      if (node.type === "text" && typeof node.value === "string") {
        node.value = node.value.replace(/\u200b/g, "");
      }
      if (Array.isArray(node.children)) node.children.forEach(walk as (n: unknown) => void);
    };
    walk(tree);
  };
}
