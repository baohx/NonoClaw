import { useTheme } from "../theme";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeHighlight from "rehype-highlight";
import rehypeKatex from "rehype-katex";
import React, { useEffect, useRef } from "react";
import type { ComponentPropsWithoutRef, ReactNode } from "react";
import { fixCjkFlanking, stripZwsp } from "../markdown-flanking";

interface Props {
  content: string;
}

/** Remove active content from Mermaid's generated SVG even when the
 * bundled Mermaid sanitizer changes behavior across versions. */
function hardenRenderedDiagram(root: HTMLElement) {
  root
    .querySelectorAll("script, foreignObject, iframe, object, embed")
    .forEach((node) => node.remove());
  root.querySelectorAll("*").forEach((node) => {
    for (const attribute of Array.from(node.attributes)) {
      const name = attribute.name.toLowerCase();
      const value = attribute.value.replace(/[\u0000-\u0020]+/g, "").toLowerCase();
      if (name.startsWith("on")) {
        node.removeAttribute(attribute.name);
      } else if (["href", "xlink:href", "src"].includes(name)
        && (value.startsWith("javascript:") || value.startsWith("data:text/html"))) {
        node.removeAttribute(attribute.name);
      }
    }
  });
}

/** Render Mermaid from inert text after mount. */
function MermaidBlock({ source }: { source: string }) {
  const theme = useTheme();
  const ref = useRef<HTMLDivElement>(null);
  const [failed, setFailed] = React.useState(false);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let disposed = false;
    setFailed(false);
    el.replaceChildren();

    const win = window as any;
    if (!win.mermaid) {
      setFailed(true);
      return;
    }

    const node = document.createElement("div");
    node.className = "mermaid";
    node.id = `mermaid-${Math.random().toString(36).slice(2, 9)}`;
    // Never parse model output as HTML. Mermaid reads its DSL from textContent.
    node.textContent = source;
    el.appendChild(node);

    const render = async () => {
      try {
        win.mermaid.initialize({
          startOnLoad: false,
          theme: theme === "dark" ? "dark" : "neutral",
          securityLevel: "strict",
          htmlLabels: false,
        });
        await win.mermaid.run({ nodes: [node], suppressErrors: true });
        if (!disposed) hardenRenderedDiagram(el);
      } catch {
        if (!disposed) {
          el.replaceChildren();
          setFailed(true);
        }
      }
    };
    void render();

    return () => {
      disposed = true;
      el.replaceChildren();
    };
  }, [source, theme]);

  return (
    <div className="mermaid-container">
      <div ref={ref} className="mermaid-render-target" hidden={failed} />
      {failed && <pre className="mermaid-raw">{source}</pre>}
    </div>
  );
}

/** Recursively extract plain text from React children (pierces hljs spans). */
function extractText(node: ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(extractText).join("");
  if (React.isValidElement<{ children?: ReactNode }>(node)) {
    return extractText(node.props.children);
  }
  return "";
}

/** Raw SVG is active browser content, so show it as source until a strict
 * allowlist renderer is available. */
function SvgBlock({ source }: { source: string }) {
  return (
    <pre className="svg-source" aria-label="SVG source (preview disabled for security)">
      <code>{source}</code>
    </pre>
  );
}

/** Render an ECharts chart from inert JSON option data. */
function EChartsBlock({ source }: { source: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [status, setStatus] = React.useState<"pending" | "active" | "chart unavailable" | "error">("pending");
  const [error, setError] = React.useState("");

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let chart: any = null;
    let observer: ResizeObserver | null = null;
    let frame = 0;
    let disposed = false;
    let retried = false;
    let retryTimer = 0;

    const dispose = () => {
      if (frame) cancelAnimationFrame(frame);
      observer?.disconnect();
      observer = null;
      if (chart) {
        try { chart.dispose(); } catch {}
        chart = null;
      }
    };
    const scheduleResize = () => {
      if (!chart || disposed || el.clientWidth <= 0 || el.clientHeight <= 0 || frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        if (chart && el.clientWidth > 0 && el.clientHeight > 0) chart.resize();
      });
    };
    const initialize = (isRetry: boolean) => {
      if (disposed || chart) return;
      const win = window as any;
      if (!win.echarts) {
        if (isRetry) {
          setStatus("chart unavailable");
          setError("ECharts library is unavailable");
        }
        return;
      }
      try {
        const option = JSON.parse(source);
        if (!option || typeof option !== "object") throw new Error("Chart Source must be a JSON object or array");
        chart = win.echarts.init(el);
        chart.setOption(option);
        if (typeof ResizeObserver !== "undefined") {
          observer = new ResizeObserver(scheduleResize);
          observer.observe(el);
        }
        scheduleResize();
        setError("");
        setStatus("active");
      } catch (reason) {
        dispose();
        setStatus("error");
        setError(reason instanceof Error ? reason.message : "ECharts rejected the option");
      }
    };
    const retryOnce = () => {
      if (retried || disposed || chart) return;
      retried = true;
      initialize(true);
    };

    setStatus("pending");
    setError("");
    initialize(false);
    if (!chart) {
      window.addEventListener("echarts-ready", retryOnce, { once: true });
      retryTimer = window.setTimeout(retryOnce, 250);
    }
    return () => {
      disposed = true;
      window.removeEventListener("echarts-ready", retryOnce);
      if (retryTimer) window.clearTimeout(retryTimer);
      dispose();
    };
  }, [source]);

  const copySource = async () => {
    try { await navigator.clipboard.writeText(source); } catch {}
  };

  return (
    <figure className="echarts-block" data-chart-status={status}>
      <div ref={ref} style={{ width: "100%", minHeight: 320 }} />
      <figcaption role="status">
        <span>{status}{error ? ` · ${error}` : ""}</span>
        <button type="button" onClick={copySource}>copy chart source</button>
      </figcaption>
      <details>
        <summary>Chart Source</summary>
        <pre><code>{source}</code></pre>
      </details>
    </figure>
  );
}

const PIPE = ""; // private-use char as pipe placeholder inside math

/** Recursively restore pipe placeholders in React children, preserving React elements. */
function restorePipes(children: ReactNode): ReactNode {
  if (typeof children === "string") return children.split(PIPE).join("|");
  if (Array.isArray(children))
    return React.Children.map(children, (c) => restorePipes(c));
  if (React.isValidElement<{ children?: ReactNode }>(children)) {
    const childProps = children.props as { children?: ReactNode };
    if (childProps.children !== undefined) {
      return React.cloneElement(children, {
        children: restorePipes(childProps.children),
      });
    }
  }
  return children;
}

/** Messages this short parse instantly — visibility gating would cost more
 * (placeholder + observer churn) than it saves. */
const LAZY_MIN_CHARS = 400;

export default function Markdown({ content }: Props) {
  if (content.length < LAZY_MIN_CHARS) {
    return <MarkdownBody content={content} />;
  }
  return <LazyMarkdownBody content={content} />;
}

/** Gate expensive markdown parsing behind visibility: off-screen rows
 * render a cheap text placeholder (keeps virtualized scroll height roughly
 * stable); once near the viewport the full parse mounts and stays mounted
 * (streaming rows never re-enter the placeholder state). */
function LazyMarkdownBody({ content }: Props) {
  const [visible, setVisible] = React.useState(false);
  const ref = useRef<HTMLDivElement>(null);

  React.useEffect(() => {
    if (visible) return;
    const el = ref.current;
    if (!el) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) setVisible(true);
    }, { root: null, rootMargin: "1200px 0px" });
    observer.observe(el);
    return () => observer.disconnect();
  }, [visible]);

  if (!visible) {
    // Cheap stand-in: first lines as plain text. Matches the full render's
    // height closely enough for the virtual scroller's measured heights.
    const preview = content.slice(0, 400).replace(/\s+$/, "");
    return (
      <div ref={ref} className="markdown-body markdown-body--lazy">
        <pre className="markdown-lazy-preview">{preview}{content.length > 400 ? "\n…" : ""}</pre>
      </div>
    );
  }
  return <MarkdownBody content={content} />;
}

function MarkdownBody({ content }: Props) {
  // Protect | inside $...$ and $$...$$ so GFM table parser doesn't split on them.
  const processed = fixCjkFlanking(
    content
      .replace(/\$\$([\s\S]+?)\$\$/g, (_, inner: string) =>
        `$$${inner.split("|").join(PIPE)}$$`
      )
      .replace(/\$([^$\n]+?)\$/g, (_, inner: string) =>
        `$${inner.split("|").join(PIPE)}$`
      )
  );

  return (
    <div className="markdown-body">
      <ReactMarkdown
        remarkPlugins={[remarkMath, remarkGfm]}
        rehypePlugins={[rehypeHighlight, rehypeKatex, stripZwsp]}
        components={{
          pre({ children, ...props }: any) {
            // children is the <code> element; with rehype-highlight its
            // children are highlighted spans — pierce them for raw source.
            const codeEl = Array.isArray(children) ? children[0] : children;
            const codeProps = React.isValidElement<{ className?: string }>(codeEl)
              ? (codeEl.props as { className?: string })
              : {};
            const className = codeProps.className || "";
            const lang = /language-(\w+)/.exec(className)?.[1];
            const source = extractText(children).replace(/\n$/, "");
            if (lang === "mermaid") {
              return <MermaidBlock source={source} />;
            }
            if (lang === "svg") {
              return <SvgBlock source={source} />;
            }
            if (lang === "echarts") {
              return <EChartsBlock source={source} />;
            }
            return <pre {...props}>{children}</pre>;
          },
          a: ({ href, children }) => (
            <a href={href} target="_blank" rel="noopener noreferrer">
              {children}
            </a>
          ),
          img: ({ src, alt, ...props }: ComponentPropsWithoutRef<"img">) => (
            <img
              src={src}
              alt={alt}
              style={{ maxWidth: "100%", height: "auto", borderRadius: 8 }}
              {...props}
            />
          ),
          td: ({ children, ...props }: ComponentPropsWithoutRef<"td">) => (
            <td {...props}>{restorePipes(children)}</td>
          ),
          th: ({ children, ...props }: ComponentPropsWithoutRef<"th">) => (
            <th {...props}>{restorePipes(children)}</th>
          ),
        }}
      >
        {processed}
      </ReactMarkdown>
    </div>
  );
}
