import { memo } from "react";
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
import { oneDark } from "react-syntax-highlighter/dist/esm/styles/prism";

// Memoized because Prism tokenizes the entire string synchronously on the main
// thread; without memo, any parent re-render (panel resize, tab focus, store
// updates) re-tokenizes large files and blocks the UI.
export const CodeBlock = memo(function CodeBlock({
  code,
  language = "text",
  showLineNumbers = true,
}: {
  code: string;
  language?: string;
  showLineNumbers?: boolean;
}) {
  return (
    <SyntaxHighlighter
      language={language}
      style={oneDark}
      showLineNumbers={showLineNumbers}
      customStyle={{
        margin: 0,
        minHeight: "100%",
        overflowX: "auto",
        background: "transparent",
        color: "var(--text-primary)",
        fontSize: "12px",
        lineHeight: 1.55,
        whiteSpace: "pre",
      }}
      codeTagProps={{ className: "mono", style: { whiteSpace: "pre" } }}
    >
      {code}
    </SyntaxHighlighter>
  );
});
