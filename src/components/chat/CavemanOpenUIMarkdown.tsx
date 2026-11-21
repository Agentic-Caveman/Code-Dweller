import { useMemo, type CSSProperties, type ReactNode } from "react";
import { MarkDownRenderer, TextContentWrapper } from "@openuidev/react-ui";
import { CavemanCodeBlock } from "./CavemanCodeBlock";
import { splitStandaloneMarkdownCode } from "../../lib/cavemanMarkdownCodeSections";

function WithSharedCodeBlocks({ markdown, renderMarkdown }: {
  markdown: string;
  renderMarkdown: (text: string) => ReactNode;
}) {
  const sections = useMemo(() => splitStandaloneMarkdownCode(markdown), [markdown]);
  // Leave all-factual/ordinary prose completely within the vendor renderer.
  if (sections.length === 1 && sections[0].kind === "markdown") return <>{renderMarkdown(markdown)}</>;
  return (
    <div className="flex min-w-0 flex-col gap-3">
      {sections.map((section, index) => section.kind === "code"
        ? <CavemanCodeBlock key={index} language={section.language} codeString={section.code} />
        : section.text.trim()
          ? <div key={index}>{renderMarkdown(section.text)}</div>
          : null)}
    </div>
  );
}

export function CavemanOpenUITextContent({ text, size }: {
  text: string; size?: "small" | "default" | "large" | "small-heavy" | "large-heavy";
}) {
  const sizeVar: Record<NonNullable<typeof size>, string> = {
    small: "sm",
    default: "default",
    large: "lg",
    "small-heavy": "sm-heavy",
    "large-heavy": "lg-heavy",
  };
  const token = sizeVar[size ?? "default"];
  const style = token === "default" ? undefined : {
    "--openui-text-body-default": `var(--openui-text-body-${token})`,
    "--openui-text-body-default-letter-spacing": `var(--openui-text-body-${token}-letter-spacing)`,
  } as CSSProperties;
  return (
    <div style={style}>
      <WithSharedCodeBlocks markdown={text}
        renderMarkdown={(part) => <TextContentWrapper textMarkdown={part} />} />
    </div>
  );
}

export function CavemanOpenUIMarkDownRenderer({ textMarkdown, variant }: {
  textMarkdown: string; variant?: "clear" | "card" | "sunk";
}) {
  return (
    <WithSharedCodeBlocks markdown={textMarkdown}
      renderMarkdown={(part) => <MarkDownRenderer textMarkdown={part} variant={variant} />} />
  );
}
