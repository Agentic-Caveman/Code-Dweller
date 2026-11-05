import type { ReactNode } from "react";
import type { MarkStyle } from "../../lib/paintingGeometry";

/**
 * Floating style panel shared by the overlay and the Cave Wall editor —
 * Excalidraw's property panel translated to the Cave's dark ground. Changing
 * a value applies to the next mark and to the current selection.
 */

const STROKE_COLORS: Array<{ value: string; label: string }> = [
  { value: "#e8ecf1", label: "White" },
  { value: "#9b6bcf", label: "Purple" },
  { value: "#4f9dd9", label: "Blue" },
  { value: "#3dba6e", label: "Green" },
  { value: "#e8863c", label: "Orange" },
  { value: "#e05f5f", label: "Red" },
];

const BACKGROUND_COLORS: Array<{ value: string; label: string }> = [
  { value: "transparent", label: "None" },
  { value: "#ff5c3833", label: "Ink" },
  { value: "#e8863c33", label: "Orange" },
  { value: "#e8c26833", label: "Gold" },
  { value: "#69c46f33", label: "Green" },
  { value: "#e05f5f33", label: "Red" },
];

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="mb-2 last:mb-0">
      <div className="mono mb-1 text-micro uppercase tracking-[1px] text-[var(--text-muted)]">{label}</div>
      <div className="flex flex-wrap items-center gap-1">{children}</div>
    </div>
  );
}

function Chip({
  active,
  title,
  onClick,
  children,
}: {
  active: boolean;
  title: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      title={title}
      onClick={onClick}
      className={`mono flex h-6 min-w-6 items-center justify-center rounded-control border px-1 text-label transition ${
        active
          ? "border-[rgba(var(--mode-accent-rgb),0.6)] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]"
          : "border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
      }`}
    >
      {children}
    </button>
  );
}

function Swatch({
  color,
  active,
  title,
  onClick,
}: {
  color: string;
  active: boolean;
  title: string;
  onClick: () => void;
}) {
  const none = color === "transparent";
  return (
    <button
      type="button"
      title={title}
      onClick={onClick}
      className={`h-6 w-6 rounded-control border transition ${
        active ? "border-[rgba(var(--mode-accent-rgb),0.9)]" : "border-[var(--glass-border)] hover:border-[rgba(var(--mode-accent-rgb),0.4)]"
      }`}
      style={
        none
          ? { background: "repeating-linear-gradient(45deg, transparent, transparent 4px, rgba(255,255,255,0.12) 4px, rgba(255,255,255,0.12) 6px)" }
          : { background: color }
      }
    />
  );
}

export function StylePanel({ style, onChange }: { style: MarkStyle; onChange: (patch: Partial<MarkStyle>) => void }) {
  return (
    <div className="w-[192px] rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.94)] p-2.5 shadow-[0_12px_36px_rgba(0,0,0,0.5)]">
      <Row label="Stroke">
        {STROKE_COLORS.map((entry) => (
          <Swatch
            key={entry.value}
            color={entry.value}
            title={entry.label}
            active={style.strokeColor === entry.value}
            onClick={() => onChange({ strokeColor: entry.value })}
          />
        ))}
      </Row>
      <Row label="Background">
        {BACKGROUND_COLORS.map((entry) => (
          <Swatch
            key={entry.value}
            color={entry.value}
            title={entry.label}
            active={style.backgroundColor === entry.value}
            onClick={() => onChange({ backgroundColor: entry.value })}
          />
        ))}
      </Row>
      {style.backgroundColor !== "transparent" && (
        <Row label="Fill">
          <Chip active={style.fillStyle === "hachure"} title="Hachure fill" onClick={() => onChange({ fillStyle: "hachure" })}>
            hachure
          </Chip>
          <Chip active={style.fillStyle === "solid"} title="Solid fill" onClick={() => onChange({ fillStyle: "solid" })}>
            solid
          </Chip>
        </Row>
      )}
      <Row label="Stroke width">
        <Chip active={style.strokeWidth === 1} title="Thin" onClick={() => onChange({ strokeWidth: 1 })}>
          <span className="block h-[1.5px] w-4 rounded bg-current" />
        </Chip>
        <Chip active={style.strokeWidth === 2} title="Medium" onClick={() => onChange({ strokeWidth: 2 })}>
          <span className="block h-[2.5px] w-4 rounded bg-current" />
        </Chip>
        <Chip active={style.strokeWidth === 4} title="Bold" onClick={() => onChange({ strokeWidth: 4 })}>
          <span className="block h-[4px] w-4 rounded bg-current" />
        </Chip>
      </Row>
      <Row label="Stroke style">
        <Chip active={style.strokeStyle === "solid"} title="Solid" onClick={() => onChange({ strokeStyle: "solid" })}>
          —
        </Chip>
        <Chip active={style.strokeStyle === "dashed"} title="Dashed" onClick={() => onChange({ strokeStyle: "dashed" })}>
          - -
        </Chip>
        <Chip active={style.strokeStyle === "dotted"} title="Dotted" onClick={() => onChange({ strokeStyle: "dotted" })}>
          ···
        </Chip>
      </Row>
      <Row label="Sloppiness">
        <Chip active={style.roughness === 0} title="Architect (clean)" onClick={() => onChange({ roughness: 0 })}>
          arch
        </Chip>
        <Chip active={style.roughness === 1} title="Artist" onClick={() => onChange({ roughness: 1 })}>
          artist
        </Chip>
        <Chip active={style.roughness === 2} title="Cartoonist (wild)" onClick={() => onChange({ roughness: 2 })}>
          wild
        </Chip>
      </Row>
      <Row label="Edges">
        <Chip active={style.edges === "sharp"} title="Sharp corners" onClick={() => onChange({ edges: "sharp" })}>
          sharp
        </Chip>
        <Chip active={style.edges === "round"} title="Rounded corners / curved bends" onClick={() => onChange({ edges: "round" })}>
          round
        </Chip>
      </Row>
      <Row label="Font size">
        <Chip active={style.fontSize === 16} title="Small" onClick={() => onChange({ fontSize: 16 })}>
          S
        </Chip>
        <Chip active={style.fontSize === 20} title="Medium" onClick={() => onChange({ fontSize: 20 })}>
          M
        </Chip>
        <Chip active={style.fontSize === 28} title="Large" onClick={() => onChange({ fontSize: 28 })}>
          L
        </Chip>
        <Chip active={style.fontSize === 36} title="Extra large" onClick={() => onChange({ fontSize: 36 })}>
          XL
        </Chip>
      </Row>
      <Row label={`Opacity · ${style.opacity}%`}>
        <input
          type="range"
          min={10}
          max={100}
          step={10}
          value={style.opacity}
          onChange={(event) => onChange({ opacity: Number(event.target.value) })}
          className="w-full accent-[var(--mode-accent)]"
        />
      </Row>
    </div>
  );
}
