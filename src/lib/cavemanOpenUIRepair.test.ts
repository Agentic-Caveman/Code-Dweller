import { describe, expect, it } from "vitest";
import { richCavemanOpenUILibraries } from "../components/chat/CavemanGeneratedOpenUI";
import {
  findOpenUIFailures, normalizeOpenUIOptionalText, openUIFingerprint, repairPrompt, replaceOpenUIStatement,
  validateOpenUIRepair,
} from "./cavemanOpenUIRepair";

const library = richCavemanOpenUILibraries.Stack;
const good = [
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

const invalid = [
  'root = Stack([map, info])',
  'map = GeoMap("Walk", ["Harlem Meer", "Reservoir"], [40.796, 40.780], [-73.951, -73. स9588], true)',
  'info = TextContent("Walk through the park.")',
].join("\n");

describe("targeted OpenUI repair", () => {
  it("does not misclassify valid charts, tables, and reactive references", () => {
    const errors = findOpenUIFailures(good, library);
    expect(errors).toEqual([]);
  });
  it("normalizes only literal nulls in compatible optional text arguments", () => {
    const source = [
      'root = Stack([rows, note, map])',
      'rows = SnippetCardBlock([first, second], "grid")',
      'first = SnippetCardItem("first", label, value)',
      'second = SnippetCardItem("second", ImageText("image.png", "Picture", "Image", null), Text("text", "22", null))',
      'label = IconText(Icon("clock", "time"), "neutral", "m", "Duration", null)',
      'value = BoldText("text", "90 minutes", null)',
      'note = TextContent("The literal text IconText(Icon(\\"clock\\"), \\"neutral\\", \\"m\\", \\"Date\\", null) should stay unchanged.")',
      'map = GeoMap("Walk", ["One", "Two"], [40.8, 40.78], [-73.95, -73. स9588], true)',
    ].join("\n");
    const normalized = normalizeOpenUIOptionalText(source, library);
    expect(normalized).toContain('label = IconText(Icon("clock", "time"), "neutral", "m", "Duration", "")');
    expect(normalized).toContain('value = BoldText("text", "90 minutes", "")');
    expect(normalized).toContain('Text("text", "22", "")');
    expect(normalized).toContain('ImageText("image.png", "Picture", "Image", "")');
    expect(normalized).toContain('The literal text IconText(Icon(\\"clock\\"),');
    expect(normalized).toContain('-73. स9588');
    expect(source).toContain('"Duration", null');
    expect(normalizeOpenUIOptionalText(normalized, library)).toBe(normalized);
    expect(findOpenUIFailures(source, library)).toEqual([
      expect.objectContaining({ statementId: "map", property: "longitudes.1" }),
    ]);
  });

  it("restores the historical SnippetCardBlock boolean responsive argument without changing saved source", () => {
    const source = [
      'root = Stack([rows])',
      'rows = SnippetCardBlock([distanceRow, timeRow, sightseeingRow], true)',
      'distanceRow = SnippetCardItem("distance", distanceLabel, distanceValue)',
      'timeRow = SnippetCardItem("time", timeLabel, timeValue)',
      'sightseeingRow = SnippetCardItem("sights", sightsLabel, sightsValue)',
      'distanceLabel = IconText(Icon("route", "travel"), "neutral", "m", "Distance", null)',
      'distanceValue = BoldText("text", "3 miles", null)',
      'timeLabel = IconText(Icon("clock", "time"), "neutral", "m", "Duration", null)',
      'timeValue = BoldText("text", "2 hours", null)',
      'sightsLabel = IconText(Icon("star", "travel"), "neutral", "m", "Highlights", null)',
      'sightsValue = BoldText("text", "North Woods", null)',
    ].join("\n");
    const normalized = normalizeOpenUIOptionalText(source, library);
    expect(normalized).toContain('rows = SnippetCardBlock([distanceRow, timeRow, sightseeingRow], "grid", true)');
    expect(normalized).toContain('distanceLabel = IconText(Icon("route", "travel"), "neutral", "m", "Distance", "")');
    expect(source).toContain('SnippetCardBlock([distanceRow, timeRow, sightseeingRow], true)');
    expect(findOpenUIFailures(source, library)).toEqual([]);
    expect(normalizeOpenUIOptionalText(normalized, library)).toBe(normalized);
    expect(normalizeOpenUIOptionalText('rows = SnippetCardBlock([one, two], false)', library))
      .toBe('rows = SnippetCardBlock([one, two], "grid", false)');
    expect(normalizeOpenUIOptionalText('rows = SnippetCardBlock([one, two], true, false)', library))
      .toBe('rows = SnippetCardBlock([one, two], true, false)');
  });

  it("keeps required nulls and invalid layouts invalid", () => {
    const source = [
      'root = Stack([rows, bad])',
      'rows = SnippetCardBlock([one, two], "list")',
      'one = SnippetCardItem("one", IconText(Icon("clock", "time"), "neutral", "m", "Duration", null), BoldText("text", "90m", null))',
      'two = SnippetCardItem("two", IconText(Icon("clock", "time"), "neutral", "m", "Route", null), Text("text", "South", null))',
      'bad = Text("text", null, null)',
    ].join("\n");
    const normalized = normalizeOpenUIOptionalText(source, library);
    expect(normalized).toContain('rows = SnippetCardBlock([one, two], "list")');
    expect(normalized).toContain('bad = Text("text", null, "")');
    const failures = findOpenUIFailures(source, library);
    expect(failures).toContainEqual(expect.objectContaining({
      statementId: "rows", component: "SnippetCardBlock", property: "layout",
    }));
    expect(failures).toContainEqual(expect.objectContaining({
      statementId: "bad", component: "Text", property: "value",
    }));
    const layoutFailure = failures.find((failure) => failure.statementId === "rows")!;
    const repaired = validateOpenUIRepair(source, layoutFailure,
      'rows = SnippetCardBlock([one, two], "grid")', library);
    expect(repaired).toContain('bad = Text("text", null, null)');
    expect(repaired).toContain('rows = SnippetCardBlock([one, two], "grid")');
  });

  it("identifies invalid geographic data without losing sibling components", () => {
    const errors = findOpenUIFailures(invalid, library);
    expect(errors).toEqual([
      expect.objectContaining({ statementId: "map", component: "GeoMap", property: "longitudes.1" }),
    ]);
    const prompt = repairPrompt(invalid, errors[0]!);
    expect(prompt[1].content).toContain("longitudes.1");
    expect(validateOpenUIRepair(invalid, errors[0]!,
      'map = GeoMap("Walk", ["Harlem Meer", "Reservoir"], [40.796, 40.780], [-73.951, -73.9588], true)',
      library)).toContain('info = TextContent("Walk through the park.")');
    expect(validateOpenUIRepair(invalid, errors[0]!, "UNREPAIRABLE", library)).toBeNull();
    expect(validateOpenUIRepair(invalid, errors[0]!,
      'map = GeoMap("Walk", ["Harlem Meer", "Reservoir"], [40.799, 40.780], [-73.951, -73.9588], true)',
      library)).toBeNull();
    expect(validateOpenUIRepair(invalid, errors[0]!,
      'map = Callout("info", "Not a map", "Replaced component")',
      library)).toBeNull();
    expect(replaceOpenUIStatement(invalid, "map", 'info = TextContent("Hijack")')).toBeNull();
    expect(openUIFingerprint(invalid)).not.toBe(openUIFingerprint(good));
  });
  it("detects map array-length mismatches even when individual values pass the schema", () => {
    const source = [
      "root = Stack([map])",
      'map = GeoMap("Mismatch", ["One", "Two"], [40.8], [-73.95, -73.94], true)',
    ].join("\n");
    expect(findOpenUIFailures(source, library)).toContainEqual(expect.objectContaining({
      statementId: "map", component: "GeoMap", property: "locations",
    }));
  });
});
