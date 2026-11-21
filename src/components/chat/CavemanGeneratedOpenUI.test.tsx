import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import TestRenderer, { act } from "react-test-renderer";
import { openuiChatPromptOptions, openuiPromptOptions } from "@openuidev/react-ui/genui-lib";
import {
  CavemanGeneratedOpenUI,
  cavemanOpenUIPrompt,
  cavemanOpenUIChatPrompt,
  cavemanCardCompositionGuidance,
  richCavemanOpenUILibraries,
  splitCavemanOpenUI,
} from "./CavemanGeneratedOpenUI";
import { hasCavemanOpenUI, offersCavemanGeneratedUI } from "../../lib/cavemanOpenUIRequest";
import { cavemanMapPoints } from "./CavemanGeoMap";
import { useInferenceStreamStore } from "../../stores/inferenceStreamStore";
import { findOpenUIFailures, OPENUI_REPAIR_STATE_KEY } from "../../lib/cavemanOpenUIRepair";

// react-test-renderer has no document for ThemeProvider's CSS injection.
// Rendering and state still use the real OpenUI Lang and component libraries.
vi.mock("@openuidev/react-ui", async (importOriginal) => ({
  ...await importOriginal<typeof import("@openuidev/react-ui")>(),
  ThemeProvider: ({ children }: { children: React.ReactNode }) => children,
}));

const modelAuthoredResponse = [
  "Here is a comparison you can explore.",
  "```openui",
  'root = Board("Model choices", "Choose your priority", [a, b, c])',
  'a = Explanation("Trade-offs", "Faster models may sacrifice accuracy.")',
  'b = Options("Priority", ["Speed", "Quality", "Memory"], 0)',
  'c = Range("Minimum context", 32, 256, 16, 128, "K")',
  "```",
].join("\n");

// Actual frontier models omitted the requested backtick wrapper, which left
// their valid-looking OpenUI programs displayed as raw chat Markdown.
const rawModelResponse = [
  "**Selecting scenic waypoints**",
  'root = Board("Central Park walking route", "North to south", [route, estimate, preferences])',
  'route = Explanation("Scenic route", "Walk through North Woods and past the Reservoir.")',
  'estimate = Fact("Walking time", "About 90 minutes", "Estimate, not live navigation")',
  'preferences = Options("Route priority", ["Scenery", "Directness"], 0)',
].join("\n");

const selectableRoutes = [
  'root = Board("Walking routes", "Pick your preferred route", [choices, route])',
  '$choice = "Scenic"',
  'choices = Options("Walking priority", ["Scenic", "Direct", "Quiet"], 0, $choice)',
  'route = $choice == "Scenic" ? scenic : $choice == "Direct" ? direct : quiet',
  'scenic = Explanation("Scenic itinerary", "Enter at 110th Street; pass the Reservoir; exit at 59th Street.")',
  'direct = Explanation("Direct itinerary", "Enter at 110th Street; follow the main southbound path; exit at Columbus Circle.")',
  'quiet = Explanation("Quiet itinerary", "Enter by North Woods; follow quieter western paths; exit near 59th Street.")',
].join("\n");

const richFullResponse = [
  'root = Stack([title, summary, chart, comparison, tabs], "column", "l")',
  'title = TextContent("Travel options", "large-heavy")',
  'summary = Callout("info", "Plan your day", "Compare the routes visually.")',
  'chart = BarChart(labels, [series], "grouped")',
  'labels = ["Scenic", "Direct", "Quiet"]',
  'series = Series("Minutes", [95, 65, 85])',
  'comparison = Table([Col("Route", labels), Col("Time (min)", [95, 65, 85])])',
  'tabs = Tabs([tab1, tab2])',
  'tab1 = TabItem("route", "Route", routeDetail)',
  'routeDetail = [TextContent("Scenic highlights: Reservoir and Bow Bridge.")]',
  'tab2 = TabItem("tips", "Tips", tipDetail)',
  'tipDetail = [TextContent("Allow time for stops.")]',
].join("\n");
const richChatResponse = [
  'root = Card([title, summary])',
  'title = TextContent("Central Park", "large-heavy")',
  'summary = Callout("info", "Walking ideas", "Three routes to consider.")',
].join("\n");

describe("Caveman generated OpenUI", () => {
  it("uses the same Code Dweller code surface for saved Stack and Card programs", () => {
    for (const root of ["Stack([code])", "Card([code])"]) {
      const html = renderToStaticMarkup(<CavemanGeneratedOpenUI
        content={`root = ${root}\ncode = CodeBlock("rust", "fn main() {}")`} streaming={false} />);
      expect(html).toContain('data-caveman-code-block="true"');
      expect(html).toContain('data-visible-lines="24"');
      expect(html).not.toContain("No wrap");
      expect(html).toContain("Wrap");
      expect(html).not.toContain("openui-code-block-syntax-highlighter");
    }
  });

  it("uses shared Shiki for complete code fences in OpenUI text components", () => {
    const markdown = "Explanation before.\n\n```rust\nfn main() {}\n```\n\n[Source](https://example.com)";
    for (const root of ["Stack([content])", "Card([content])"]) {
      for (const component of ["TextContent", "MarkDownRenderer"]) {
        const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={[
          `root = ${root}`,
          `content = ${component}(${JSON.stringify(markdown)})`,
        ].join("\n")} streaming={false} />);
        expect(html, `${root} / ${component}`).toContain('data-caveman-code-block="true"');
        expect(html).toContain("Explanation before");
        expect(html).toContain("Source");
        expect(html).not.toContain("openui-code-block-syntax-highlighter");
      }
    }
  });
  it("omits official examples while preserving Card rules and interactive guidance", () => {
    const examples = [...(openuiPromptOptions.examples ?? []), ...(openuiChatPromptOptions.examples ?? [])];
    const rules = openuiChatPromptOptions.additionalRules ?? [];
    expect(examples.length).toBeGreaterThan(5);
    expect(rules.length).toBeGreaterThan(30);
    for (const example of examples) {
      expect(cavemanCardCompositionGuidance).not.toContain(example);
      expect(cavemanOpenUIPrompt).not.toContain(example);
      expect(cavemanOpenUIChatPrompt).not.toContain(example);
    }
    for (const rule of rules) {
      expect(cavemanCardCompositionGuidance).toContain(rule);
    }
    expect(cavemanOpenUIPrompt).not.toContain("## Examples");
    expect(cavemanCardCompositionGuidance).not.toContain("### Official Card examples");
    for (const section of ["## Component Signatures", "## Query", "## Mutation", "## Action", "## Interactive Filters", "## Forms", "## Data Workflow"]) {
      expect(cavemanOpenUIPrompt).toContain(section);
    }
    expect(cavemanCardCompositionGuidance).not.toContain("## Component Signatures");
    expect(cavemanOpenUIPrompt).toContain("Image URLs must be real");
  });
  it("composes prose and visuals together without requiring a fixed template", () => {
    expect(cavemanOpenUIPrompt).toContain("compose the written content and visual elements together as one coherent answer");
    expect(cavemanOpenUIPrompt).toContain("Neither format is the mandatory backbone");
    expect(cavemanOpenUIPrompt).toContain("include relevant, sourced photography in the answer itself");
    expect(cavemanOpenUIPrompt).toContain("perform targeted image retrieval");
    expect(cavemanOpenUIPrompt).toContain("Compose with clear hierarchy");
    expect(cavemanOpenUIPrompt).toContain("Use Markdown alone for ordinary conversation, short factual replies");
  });

  it("documents automatic step numbering and field-specific Markdown support", () => {
    expect(cavemanOpenUIPrompt).toContain("Steps automatically numbers its items");
    expect(cavemanOpenUIPrompt).toContain("Use descriptive StepsItem titles without numeric prefixes");
    expect(cavemanOpenUIPrompt).toContain("TextContent.text and Callout.description render Markdown links");
    expect(cavemanOpenUIPrompt).toContain("both TextCallout.title and TextCallout.description render plain text");
    expect(cavemanOpenUIPrompt).toContain("put its source links in an adjacent TextContent");
    expect(cavemanOpenUIPrompt).toContain("Do not remove a needed citation to fit a component");
  });

  it("automatically numbers descriptive step titles without a second numeric prefix", () => {
    const response = [
      'root = Stack([steps])',
      'steps = Steps([StepsItem("Enter at Lenox Avenue", "Start at the park entrance."), StepsItem("Walk south", "Follow the pedestrian paths.")])',
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
    expect(html).toContain('class="openui-step-number-inner">1</div>');
    expect(html).toContain('class="openui-step-number-inner">2</div>');
    expect(html).toContain('class="openui-step-title">Enter at Lenox Avenue</span>');
    expect(html).toContain('class="openui-step-title">Walk south</span>');
  });

  it("distinguishes literal TextCallout strings from Markdown-enabled descriptions", () => {
    const link = "[Official closures](https://example.com/alerts)";
    const response = [
      'root = Stack([plain, banner, prose])',
      `plain = TextCallout("warning", "Closures", ${JSON.stringify(link)})`,
      `banner = Callout("warning", "Closures", ${JSON.stringify(link)})`,
      `prose = TextContent(${JSON.stringify(link)})`,
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
    expect(html).toContain(`class="openui-text-callout-content-description">${link}</span>`);
    expect(html.match(/href="https:\/\/example\.com\/alerts"/g)).toHaveLength(2);
  });

  it("renders a linked source beside a plain-text warning in both rich libraries", () => {
    for (const root of ["Stack", "Card"]) {
      const response = [
        `root = ${root}([warning, source])`,
        'warning = TextCallout("warning", "Check closures", "Follow posted diversions.")',
        'source = TextContent("[Official closures](https://example.com/alerts)")',
      ].join("\n");
      const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
      expect(html).toContain("Follow posted diversions.");
      expect(html).toContain('href="https://example.com/alerts"');
      expect(html).not.toContain("[Official closures]");
      expect(html).not.toContain("Component couldn&#x27;t be rendered");
    }
  });
  it("restores historical trip-at-a-glance rows without warnings or an AI repair", () => {
    const rows = [
      ["Dates", "April 4–7"],
      ["Destination", "New York"],
      ["Duration", "3 days"],
      ["Walking", "Scenic route"],
      ["Budget", "Flexible"],
    ];
    const response = [
      'root = Stack([title, glance])',
      'title = CardHeader("Trip at a glance")',
      'glance = SnippetCardBlock([row1, row2, row3, row4, row5], "grid")',
      ...rows.flatMap(([label, value], i) => [
        `row${i + 1} = SnippetCardItem("row${i + 1}", label${i + 1}, value${i + 1})`,
        `label${i + 1} = IconText(Icon("calendar", "travel"), "neutral", "m", ${JSON.stringify(label)}, null)`,
        `value${i + 1} = BoldText("text", ${JSON.stringify(value)}, null)`,
      ]),
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
    for (const [label, value] of rows) {
      expect(html).toContain(label);
      expect(html).toContain(value);
    }
    expect(html).not.toContain("Component couldn&#x27;t be rendered");

    // With no validation failures the one-shot repair effect has no reason
    // to request inference. The SSR check above verifies the actual output;
    // react-test-renderer cannot host OpenUI's browser-only TooltipWrapper.
    expect(findOpenUIFailures(response, richCavemanOpenUILibraries.Stack)).toEqual([]);
    expect(response).toContain('"Dates", null');
  });

  it("renders legacy boolean-layout walking cards without a component warning", () => {
    const response = [
      'root = Stack([summary, rows, route])',
      'summary = TextContent("Best route through Central Park")',
      'rows = SnippetCardBlock([distanceRow, timeRow], true)',
      'distanceRow = SnippetCardItem("distance", distanceLabel, distanceValue)',
      'timeRow = SnippetCardItem("time", timeLabel, timeValue)',
      'distanceLabel = IconText(Icon("route", "travel"), "neutral", "m", "Distance", null)',
      'distanceValue = BoldText("text", "3 miles", null)',
      'timeLabel = IconText(Icon("clock", "time"), "neutral", "m", "Duration", null)',
      'timeValue = BoldText("text", "2 hours", null)',
      'route = TextContent("Your walking route")',
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
    for (const value of ["Best route through Central Park", "Distance", "3 miles", "Duration", "2 hours", "Your walking route"]) {
      expect(html).toContain(value);
    }
    expect(html).not.toContain("Component couldn&#x27;t be rendered");
    expect(findOpenUIFailures(response, richCavemanOpenUILibraries.Stack)).toEqual([]);
  });

  it("does not show schema errors in chat when a model generates an invalid component", () => {
    const invalid = [
      'root = Stack([summary, broken], "column", "m")',
      'summary = TextContent("Walk south through Central Park.")',
      'broken = SnippetCardBlock([], "list")',
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={invalid} streaming={false} />);
    expect(html).toContain("Walk south through Central Park.");
    expect(html).not.toContain("This model generated OpenUI that could not be fully rendered.");
    expect(html).not.toContain('role="alert"');
    expect(html).not.toContain('field &quot;/layout&quot;');
  });

  it("registers a real-coordinate map in Board, Stack and Card answers", () => {
    expect(cavemanOpenUIPrompt).toContain("GeoMap(title, labels, latitudes, longitudes, connectPoints, optional details)");
    expect(richCavemanOpenUILibraries.Stack.components.GeoMap).toBeDefined();
    expect(richCavemanOpenUILibraries.Card.components.GeoMap).toBeDefined();
    const geo = 'map = GeoMap("Central Park", ["Harlem Meer", "Belvedere Castle"], [40.796, 40.779], [-73.951, -73.969], true)';
    for (const root of [
      'root = Board("Route", "Waypoints", [map])',
      'root = Stack([map], "column", "m")',
      'root = Card([map])',
    ]) {
      const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={`${root}\n${geo}`} streaming={false} />);
      expect(html).toContain("data-caveman-geo-map");
      expect(html).toContain("Central Park");
      expect(html).not.toContain("could not be fully rendered");
    }
  });

  it("rejects unmatched, invented-format and out-of-range map coordinates", () => {
    expect(cavemanMapPoints(["Harlem Meer"], [40.796], [-73.951])).toEqual([
      { label: "Harlem Meer", latitude: 40.796, longitude: -73.951 },
    ]);
    expect(cavemanMapPoints(["Harlem Meer"], [], [-73.951])).toBeUndefined();
    expect(cavemanMapPoints(["Harlem Meer"], [100], [-73.951])).toBeUndefined();
    expect(cavemanMapPoints(["Harlem Meer"], [40.796], [Number.NaN])).toBeUndefined();
    expect(cavemanMapPoints(["  "], [40.796], [-73.951])).toBeUndefined();
  });
  it("does not expose invalid map arguments as a technical chat alert", () => {
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={[
      'root = Stack([note, map])',
      'note = TextContent("Other content remains visible")',
      'map = GeoMap("Invalid map", ["One", "Two"], [40.8], [-73.9], true)',
    ].join("\n")} streaming={false} />);
    expect(html).toContain("Other content remains visible");
    expect(html).not.toContain('role="alert"');
    expect(html).not.toContain("Map locations must have matching");
  });
  it("replaces a malformed map with a visible fallback while preserving walking steps", () => {
    const response = [
      'root = Stack([map, steps])',
      'map = GeoMap("Central Park", ["Harlem Meer", "Reservoir"], [40.799, 40.78], [-73.9534, -73. स9588], true)',
      'steps = Steps([StepsItem("Walk south", "Keep to the pedestrian paths.")])',
    ].join("\n");
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false} />);
    expect(html).toContain("Map couldn&#x27;t be rendered");
    expect(html).toContain("Walk south");
    expect(html).not.toContain("data-caveman-geo-map");
  });

  it("attempts one isolated repair and persists a successful validated component", async () => {
    const response = [
      'root = Stack([map, steps])',
      'map = GeoMap("Central Park", ["Harlem Meer", "Reservoir"], [40.799, 40.78], [-73.9534, -73. स9588], true)',
      'steps = Steps([StepsItem("Walk south", "Follow paths.")])',
    ].join("\n");
    const replacement = 'map = GeoMap("Central Park", ["Harlem Meer", "Reservoir"], [40.799, 40.78], [-73.9534, -73.9588], true)';
    const originalStartStream = useInferenceStreamStore.getState().startStream;
    const startStream = vi.fn().mockResolvedValue({ status: "done", content: replacement });
    useInferenceStreamStore.setState({ startStream });
    const updates: Record<string, unknown>[] = [];
    let view!: TestRenderer.ReactTestRenderer;
    try {
      await act(async () => {
        view = TestRenderer.create(<CavemanGeneratedOpenUI content={response} streaming={false}
          sessionId="owner" messageId="answer"
          onStateChange={(_block, state) => updates.push(state)} />);
      });
      expect(startStream).toHaveBeenCalledTimes(1);
      const params = startStream.mock.calls[0]?.[1];
      expect(params).toMatchObject({ background: true, toolChoice: "none" });
      expect(params).not.toHaveProperty("enableTools");
      const repair = updates.at(-1)?.[OPENUI_REPAIR_STATE_KEY] as { status?: string; replacement?: string };
      expect(repair?.status).toBe("repaired");
      expect(repair.replacement).toContain("-73.9588");
      expect(view.root.findAllByProps({ "data-caveman-geo-map": true })).toHaveLength(1);
      await act(async () => view.unmount());
      // A restored message has the validated repair and must not bill again.
      await act(async () => {
        view = TestRenderer.create(<CavemanGeneratedOpenUI content={response} streaming={false}
          sessionId="owner" messageId="answer"
          initialState={{ 0: updates.at(-1)! }} onStateChange={() => {}} />);
      });
      expect(startStream).toHaveBeenCalledTimes(1);
      expect(view.root.findAllByProps({ "data-caveman-geo-map": true })).toHaveLength(1);
    } finally {
      await act(async () => view?.unmount());
      useInferenceStreamStore.setState({ startStream: originalStartStream });
    }
  });

  it("records one failed attempt and keeps a visible map fallback after restoration", async () => {
    const response = [
      'root = Stack([map, note])',
      'map = GeoMap("Walk", ["One", "Two"], [40.8, 40.78], [-73.95, -73. स9588], true)',
      'note = TextContent("Other content remains visible.")',
    ].join("\n");
    const oldStart = useInferenceStreamStore.getState().startStream;
    const startStream = vi.fn().mockResolvedValue({ status: "done", content: "UNREPAIRABLE" });
    useInferenceStreamStore.setState({ startStream });
    const updates: Record<string, unknown>[] = [];
    let view!: TestRenderer.ReactTestRenderer;
    try {
      await act(async () => {
        view = TestRenderer.create(<CavemanGeneratedOpenUI content={response} streaming={false}
          sessionId="owner" messageId="answer"
          onStateChange={(_block, state) => updates.push(state)} />);
      });
      expect(startStream).toHaveBeenCalledTimes(1);
      expect((updates.at(-1)?.[OPENUI_REPAIR_STATE_KEY] as { status: string }).status).toBe("failed");
      expect(view.root.findAllByProps({ "data-openui-generated-block": true })).toHaveLength(1);
      await act(async () => view.unmount());
      await act(async () => {
        view = TestRenderer.create(<CavemanGeneratedOpenUI content={response} streaming={false}
          sessionId="owner" messageId="answer" initialState={{ 0: updates.at(-1)! }}
          onStateChange={() => {}} />);
      });
      expect(startStream).toHaveBeenCalledTimes(1);
      const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={response} streaming={false}
        initialState={{ 0: updates.at(-1)! }} />);
      expect(html).toContain("Map couldn&#x27;t be rendered");
      expect(html).toContain("Other content remains visible");
    } finally {
      await act(async () => view?.unmount());
      useInferenceStreamStore.setState({ startStream: oldStart });
    }
  });
  it("offers the format in Caveman and Agentic regardless of wording, never in Code mode", () => {
    expect(offersCavemanGeneratedUI("caveman")).toBe(true);
    expect(offersCavemanGeneratedUI("agentic")).toBe(true);
    expect(offersCavemanGeneratedUI("code")).toBe(false);
  });

  it("prefers OpenUI while retaining Markdown where appropriate", () => {
    expect(cavemanOpenUIPrompt).toContain("Use OpenUI proactively");
    expect(cavemanOpenUIPrompt).toContain("not an optional extra the user must request");
    expect(cavemanOpenUIPrompt).toContain("Do not choose Markdown alone merely because a written explanation would be sufficient or easier to generate");
    expect(cavemanOpenUIPrompt).toContain("For requests involving a route or directions, include GeoMap");
    expect(cavemanOpenUIPrompt).not.toContain("Your ENTIRE response must be valid openui-lang code");
    expect(cavemanOpenUIPrompt).toContain("fenced ```openui block");
    expect(cavemanOpenUIPrompt).toContain("OpenUI Verification (only if you chose a UI)");
    expect(cavemanOpenUIPrompt).toContain("$variables");
    expect(cavemanOpenUIPrompt).toContain("root = Stack(");
    expect(cavemanOpenUIPrompt).toContain("BarChart");
    expect(cavemanOpenUIPrompt).toContain("Tabs");
    expect(cavemanOpenUIPrompt).toContain("ImageGallery");
    expect(richCavemanOpenUILibraries.Stack.root).toBe("Stack");
    expect(richCavemanOpenUILibraries.Card.root).toBe("Card");
  });

  it("recognizes native unfenced OpenUI but not ordinary prose or an inline example", () => {
    expect(hasCavemanOpenUI(rawModelResponse)).toBe(true);
    expect(hasCavemanOpenUI(richFullResponse)).toBe(true);
    expect(hasCavemanOpenUI(richChatResponse)).toBe(true);
    expect(hasCavemanOpenUI("root = Board(\"Test\", \"Test\", [a])")).toBe(true);
    expect(hasCavemanOpenUI("The syntax is root = Board(...).")).toBe(false);
    expect(hasCavemanOpenUI("The park has several paths.")).toBe(false);
  });

  it("preserves plain Markdown and supports prose mixed with a rich OpenUI response", () => {
    const normal = "The direct answer is to take the main southbound path.";
    expect(hasCavemanOpenUI(normal)).toBe(false);
    expect(splitCavemanOpenUI(normal, false)).toEqual([
      { kind: "markdown", content: normal, complete: true },
    ]);
    const mixed = `A visual comparison helps here.\n\`\`\`openui\n${richChatResponse}\n\`\`\`\nThe suggested route is only an example.`;
    expect(splitCavemanOpenUI(mixed, false).map((part) => part.kind))
      .toEqual(["markdown", "openui", "markdown"]);
    expect(renderToStaticMarkup(<CavemanGeneratedOpenUI content={mixed} streaming={false} />))
      .toContain("Walking ideas");
  });

  it("renders official rich layout primitives in existing Caveman chat with tabs, a chart, and a table", () => {
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={richFullResponse} streaming={false} />);
    expect(html).toContain('data-openui-full-library');
    expect(html).toContain("Travel options");
    expect(html).toContain("Scenic");
    expect(html).toContain("Direct");
    expect(html).toContain("Route");
    expect(html).toContain("Tips");
    expect(html).toContain("<svg");
    expect(html).not.toContain("View generated OpenUI source");
  });

  it("forwards a generated follow-up button through the existing host action callback", async () => {
    const response = [
      'root = Stack([action])',
      'action = Button("Tell me more", @ToAssistant("Tell me more about the routes"))',
    ].join("\n");
    const actions: string[] = [];
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(
        <CavemanGeneratedOpenUI content={response} streaming={false} onAction={(event) => actions.push(event.type)} />,
      );
    });
    const button = view.root.findAllByType("button").find((candidate) =>
      candidate.children.includes("Tell me more"));
    expect(button).toBeDefined();
    await act(async () => { button!.props.onClick(); });
    expect(actions).toEqual(["continue_conversation"]);
    await act(async () => view.unmount());
  });

  it("forwards a generated OpenUrl action instead of opening the system browser", async () => {
    const response = [
      'root = Stack([mapLink])',
      'mapLink = Button("Open walking route", @OpenUrl("https://example.com/walk"))',
    ].join("\n");
    const actions: Array<{ type: string; url: unknown }> = [];
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(
        <CavemanGeneratedOpenUI content={response} streaming={false}
          onAction={(event) => actions.push({ type: event.type, url: event.params.url })} />,
      );
    });
    const button = view.root.findAllByType("button").find((node) =>
      node.children.includes("Open walking route"));
    expect(button).toBeDefined();
    await act(async () => { button!.props.onClick(); });
    expect(actions).toEqual([{ type: "open_url", url: "https://example.com/walk" }]);
    await act(async () => view.unmount());
  });

  it("captures ordinary links inside generated UI rather than allowing a system-browser navigation", async () => {
    const actions: string[] = [];
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(
        <CavemanGeneratedOpenUI content={richChatResponse} streaming={false}
          onAction={(event) => actions.push(String(event.params.url))} />,
      );
    });
    const block = view.root.find((node) => node.props["data-openui-generated-block"] !== undefined);
    const preventDefault = vi.fn();
    const stopPropagation = vi.fn();
    await act(async () => {
      block.props.onClickCapture({
        target: { closest: () => ({ getAttribute: () => "https://example.com/attraction" }) },
        preventDefault,
        stopPropagation,
      });
    });
    expect(actions).toEqual(["https://example.com/attraction"]);
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(stopPropagation).toHaveBeenCalledOnce();
    await act(async () => view.unmount());
  });

  it("renders OpenUI's chat-oriented Card library without replacing Code Dweller's chat shell", () => {
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={richChatResponse} streaming={false} />);
    expect(html).toContain('data-openui-full-library');
    expect(html).toContain("Central Park");
    expect(html).toContain("Walking ideas");
  });

  it("separates prose and fenced generated UI while preserving streamed partials", () => {
    const parts = splitCavemanOpenUI(modelAuthoredResponse, false);
    expect(parts.map((part) => part.kind)).toEqual(["markdown", "openui"]);
    expect(parts[1].complete).toBe(true);
    const unfinished = splitCavemanOpenUI(modelAuthoredResponse.split("c = Range")[0], true);
    expect(unfinished[1].kind).toBe("openui");
    expect(unfinished[1].complete).toBe(false);
  });

  it("renders the model-authored program in chat with locally interactive controls", () => {
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={modelAuthoredResponse} streaming={false} />);
    expect(html).toContain("Model choices");
    expect(html).toContain("Trade-offs");
    expect(html).toContain("Priority");
    expect(html).toContain("Minimum context");
    expect(html).toContain('type="range"');
    expect(html).toContain('aria-pressed="true"');
  });

  it("renders a real-world unfenced model reply instead of showing raw Board syntax", () => {
    const parts = splitCavemanOpenUI(rawModelResponse, false);
    expect(parts.map((part) => part.kind)).toEqual(["markdown", "openui"]);
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={rawModelResponse} streaming={false} />);
    expect(html).toContain("Central Park walking route");
    expect(html).toContain("Scenic route");
    expect(html).toContain("Route priority");
    expect(html).not.toContain("View generated OpenUI source");
    expect(html).toContain('aria-pressed="true"');
  });

  it("lets the user change a generated selection locally without dispatching actions", async () => {
    // No tool provider, action callback, or inference mock is registered.
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanGeneratedOpenUI content={rawModelResponse} streaming={false} />);
    });
    const controls = view.root.findAllByType("button").filter((button) =>
      button.props["aria-pressed"] !== undefined);
    expect(controls).toHaveLength(2);
    expect(controls[0].props["aria-pressed"]).toBe(true);
    await act(async () => { controls[1].props.onClick(); });
    expect(controls[0].props["aria-pressed"]).toBe(false);
    expect(controls[1].props["aria-pressed"]).toBe(true);
    await act(async () => view.unmount());
  });

  it("uses OpenUI's native reactive variable to switch generic explanation content", async () => {
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanGeneratedOpenUI content={selectableRoutes} streaming={false} />);
    });
    const visibleHeadings = () => view.root.findAllByType("h4").map((item) => item.children.join(""));
    const options = view.root.findAllByType("button").filter((button) =>
      button.props["aria-pressed"] !== undefined);
    expect(options).toHaveLength(3);
    expect(visibleHeadings()).toContain("Scenic itinerary");
    expect(visibleHeadings()).not.toContain("Direct itinerary");
    await act(async () => { options[1].props.onClick(); });
    expect(options[1].props["aria-pressed"]).toBe(true);
    expect(visibleHeadings()).toContain("Direct itinerary");
    expect(visibleHeadings()).not.toContain("Scenic itinerary");
    await act(async () => { options[2].props.onClick(); });
    expect(visibleHeadings()).toContain("Quiet itinerary");
    expect(visibleHeadings()).not.toContain("Direct itinerary");
    await act(async () => view.unmount());
  });

  it("restores message-owned UI state and reports later changes to the owner", async () => {
    const updates: Array<{ block: number; state: Record<string, unknown> }> = [];
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanGeneratedOpenUI
        content={selectableRoutes} streaming={false}
        initialState={{ "0": { "$choice": "Quiet" } }}
        onStateChange={(block, state) => updates.push({ block, state })} />);
    });
    const headings = () => view.root.findAllByType("h4").map((node) => node.children.join(""));
    expect(headings()).toContain("Quiet itinerary");
    const buttons = view.root.findAllByType("button").filter((node) =>
      node.props["aria-pressed"] !== undefined);
    await act(async () => buttons[1]!.props.onClick());
    expect(headings()).toContain("Direct itinerary");
    expect(updates.some((update) => update.block === 0 && update.state.$choice === "Direct")).toBe(true);
    await act(async () => view.unmount());
  });

  it("uses the same primitives to switch unrelated content, with no custom route components", async () => {
    const plans = [
      'root = Board("Plan comparison", "Pick a plan", [choice, details])',
      '$plan = "Basic"',
      'choice = Options("Plan", ["Basic", "Pro"], 0, $plan)',
      'details = $plan == "Basic" ? basic : pro',
      'basic = Explanation("Basic features", "One workspace.")',
      'pro = Explanation("Pro features", "Multiple workspaces.")',
    ].join("\n");
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanGeneratedOpenUI content={plans} streaming={false} />);
    });
    const headings = () => view.root.findAllByType("h4").map((node) => node.children.join(""));
    const buttons = view.root.findAllByType("button").filter((node) => node.props["aria-pressed"] !== undefined);
    expect(headings()).toContain("Basic features");
    await act(async () => { buttons[1].props.onClick(); });
    expect(headings()).toContain("Pro features");
    expect(headings()).not.toContain("Basic features");
    await act(async () => view.unmount());
  });

  it("accepts a raw streaming program as components arrive", () => {
    const partial = 'root = Board("Live choices", "Interactive", [a])\na = Options("Preference", ["A", "B"], 0)';
    expect(splitCavemanOpenUI(partial, true).map((part) => part.kind)).toEqual(["openui"]);
    expect(splitCavemanOpenUI(partial, true)[0].complete).toBe(false);
    expect(renderToStaticMarkup(<CavemanGeneratedOpenUI content={partial} streaming={true} />))
      .toContain("Live choices");
    expect(renderToStaticMarkup(<CavemanGeneratedOpenUI content={partial} streaming={true} />))
      .toContain("Building interactive interface");
  });

  it("does not run OpenUI fenced as another language", () => {
    const source = '```typescript\nroot = Board("Example", "Example", [a])\n```';
    expect(splitCavemanOpenUI(source, false).every((part) => part.kind === "markdown")).toBe(true);
  });

  it("never leaks an unfinished OpenUI program as raw Markdown", () => {
    const unfinished = "Text\n```openui\nroot = Board(";
    expect(splitCavemanOpenUI(unfinished, false).map((part) => part.kind))
      .toEqual(["markdown", "openui"]);
    const html = renderToStaticMarkup(<CavemanGeneratedOpenUI content={unfinished} streaming={false} />);
    expect(html).toContain("Text");
    expect(html).not.toContain("root = Board(");
    expect(html).toContain("Building interactive interface");
  });
});
