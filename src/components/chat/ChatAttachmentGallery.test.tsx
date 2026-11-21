import { describe, expect, it, vi } from "vitest";
import { act } from "react";
import TestRenderer from "react-test-renderer";
import type { SmartPasteAttachment } from "../../stores/chatHistoryStore";

vi.mock("./SharedImageViewer", () => ({
  SharedImageViewer: ({ images, initialIndex, onClose }: {
    images: Array<{ src: string }>;
    initialIndex: number;
    onClose: () => void;
  }) => (
    <button type="button" data-gallery-viewer data-selected-index={initialIndex}
      data-image-count={images.length} onClick={onClose}>
      {images.map((image) => image.src).join(" ")}
    </button>
  ),
}));

import { ChatAttachmentGallery } from "./ChatAttachmentGallery";

const attachments: SmartPasteAttachment[] = [
  ...Array.from({ length: 8 }, (_, index) => ({
    id: `image-${index}`,
    filename: `image-${index}.png`,
    text: "",
    characterCount: 0,
    mode: "context" as const,
    createdAt: index,
    kind: "image" as const,
    imageBase64: `image-data-${index}`,
  })),
  {
    id: "doc", filename: "notes.txt", text: "notes", characterCount: 5,
    mode: "context", createdAt: 9,
  },
];

describe("ChatAttachmentGallery", () => {
  it("renders four compact previews and an overflow tile for eight images", async () => {
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<ChatAttachmentGallery attachments={attachments} />); });
    expect(view.root.findAll((node) => Boolean(node.props["data-smart-paste-timeline-image"]))).toHaveLength(4);
    expect(view.root.findByProps({ "data-chat-attachment-overflow": 4 }).children.join("")).toBe("+4 more");
    expect(view.root.findAllByProps({ "data-gallery-viewer": true })).toHaveLength(0);
    await act(async () => view.unmount());
  });

  it("opens any visible image or hidden image in the full eight-image viewer", async () => {
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<ChatAttachmentGallery attachments={attachments} />); });
    await act(async () => view.root.findByProps({ "data-smart-paste-timeline-image": "image-1" }).props.onClick());
    let viewer = view.root.findByProps({ "data-gallery-viewer": true });
    expect(viewer.props["data-selected-index"]).toBe(1);
    expect(viewer.props["data-image-count"]).toBe(8);
    await act(async () => viewer.props.onClick());
    expect(view.root.findAllByProps({ "data-gallery-viewer": true })).toHaveLength(0);
    await act(async () => view.root.findByProps({ "data-chat-attachment-overflow": 4 }).props.onClick());
    viewer = view.root.findByProps({ "data-gallery-viewer": true });
    expect(viewer.props["data-selected-index"]).toBe(4);
    expect(viewer.props.children).toContain("data:image/png;base64,image-data-7");
    await act(async () => view.unmount());
  });

  it("keeps up to four images visible without an overflow tile", async () => {
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<ChatAttachmentGallery attachments={attachments.slice(0, 3)} />); });
    expect(view.root.findAll((node) => Boolean(node.props["data-smart-paste-timeline-image"]))).toHaveLength(3);
    expect(view.root.findAll((node) => node.props["data-chat-attachment-overflow"] != null)).toHaveLength(0);
    await act(async () => view.unmount());
  });
});
