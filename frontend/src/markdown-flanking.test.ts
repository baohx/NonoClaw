import { fixCjkFlanking } from "./markdown-flanking.ts";
import { renderToStaticMarkup } from "react-dom/server";
import React from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeHighlight from "rehype-highlight";
import rehypeKatex from "rehype-katex";
import { stripZwsp } from "./markdown-flanking.ts";

function check(value: boolean, message: string): void { if (!value) throw new Error(`markdown-flanking invariant failed: ${message}`); }

const PIPE = "\uF000";

function render(content: string): string {
  const processed = fixCjkFlanking(
    content
      .replace(/\$\$([\s\S]+?)\$\$/g, (_, inner: string) => `$$${inner.split("|").join(PIPE)}$$`)
      .replace(/\$([^$\n]+?)\$/g, (_, inner: string) => `$${inner.split("|").join(PIPE)}$`)
  );
  return renderToStaticMarkup(
    React.createElement(ReactMarkdown, {
      remarkPlugins: [remarkMath, remarkGfm],
      rehypePlugins: [rehypeHighlight, rehypeKatex, stripZwsp],
      children: processed,
    })
  );
}

function hasStrong(html: string, text: string): boolean {
  return html.includes(`<strong>${text}</strong>`);
}

// The reported bug: CJK punctuation directly before a closing `**`.
check(hasStrong(render("我是 **Kimi**，由 **Moonshot AI（月之暗面）**开发的 AI 助手。"), "Moonshot AI（月之暗面）"), "Moonshot bold renders as <strong>");
check(hasStrong(render("**注意。**必须"), "注意。"), "bold ending in CJK punct renders");
check(hasStrong(render("**（重要）**请阅读"), "（重要）"), "bold ending in fullwidth paren renders");
check(hasStrong(render("**（括号）**文字"), "（括号）"), "bold ending in fullwidth paren before CJK renders");
check(hasStrong(render("**Moonshot AI（月之暗面）**开发"), "Moonshot AI（月之暗面）"), "bold before CJK letter renders");

// Already-working cases must not regress.
check(hasStrong(render("**Moonshot AI（月之暗面）** 开发"), "Moonshot AI（月之暗面）"), "space-delimited bold still renders");
check(hasStrong(render("**粗体**文字"), "粗体"), "CJK bold already working stays working");
check(hasStrong(render("由 **Moonshot AI** 开发"), "Moonshot AI"), "plain bold stays working");
check(hasStrong(render("我是**Kimi**的"), "Kimi"), "inline bold before CJK stays working");

// No ZWSP may leak into the rendered HTML.
const out = render("**注意。**必须");
check(!out.includes("\u200b"), "no ZWSP leaks to output");

// Math spans must not be corrupted by the ZWSP insertion.
const mathOut = render("公式 $x + y$ 与 $$\\sum_i a_i$$ 正常");
check(mathOut.includes("katex"), "inline + display math still rendered by KaTeX");

// Fenced code must not be mangled.
check(render("```\n**not bold**\n```").includes("<pre><code>**not bold**"), "code fence untouched");

console.log("markdown-flanking.test.ts — all checks passed");
