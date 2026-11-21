import { act, create } from "react-test-renderer";
import { describe, expect, test, vi } from "vitest";
import { IntegratedShellSetting } from "./IntegratedShellSetting";
import { Dropdown } from "./ui/Dropdown";

describe("Integrated Shell", () => {
  test("offers exactly the supported shells and never silently disables containment", async () => {
    const onChange = vi.fn();
    let renderer: ReturnType<typeof create>;
    await act(async () => { renderer = create(<IntegratedShellSetting state={{schema:1, enabled:true, revision:1, integratedShell:"flint"}} busy={false} onChange={onChange} />); });
    const dropdown = renderer!.root.findByType(Dropdown);
    expect(dropdown.props.options.map((option: {value:string}) => option.value)).toEqual(["flint", "powershell", "wsl2"]);
    await act(async () => dropdown.props.onChange("powershell"));
    expect(onChange).toHaveBeenCalledWith("powershell", null);
    expect(JSON.stringify(renderer!.toJSON())).toContain("Turn off Containment");
    await act(async () => renderer!.unmount());
  });
  test("identifies normal host authority separately from workspace isolation", async () => {
    let renderer: ReturnType<typeof create>;
    await act(async () => { renderer = create(<IntegratedShellSetting state={{schema:1, enabled:false, revision:2, integratedShell:"powershell"}} busy={false} onChange={() => undefined} />); });
    expect(JSON.stringify(renderer!.toJSON())).toContain("without OS containment");
    expect(JSON.stringify(renderer!.toJSON())).toContain("Workspace isolation");
    await act(async () => renderer!.unmount());
  });
});
