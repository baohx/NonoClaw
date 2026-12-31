import React, { lazy, Suspense } from "react";

interface Props {
  content: string;
}

// Markdown, Mermaid, KaTeX, and syntax highlighting are only needed when a
// conversation contains rich content. Keep those dependencies out of the
// initial application chunk and load them once the first message needs them.
const MarkdownBody = lazy(() => import("./MarkdownBody"));

export default function Markdown({ content }: Props) {
  return (
    <Suspense fallback={
      <div className="markdown-body markdown-body--lazy">
        <pre className="markdown-lazy-preview">{content.slice(0, 400)}{content.length > 400 ? "\n…" : ""}</pre>
      </div>
    }>
      <MarkdownBody content={content} />
    </Suspense>
  );
}
