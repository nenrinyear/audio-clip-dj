import type { CSSProperties, InputHTMLAttributes } from "react";

type SliderProps = Omit<InputHTMLAttributes<HTMLInputElement>, "type" | "min" | "max" | "value"> & {
  min: number;
  max: number;
  value: number;
  vertical?: boolean;
};

export function MixerSlider({ min, max, value, vertical, ...props }: SliderProps) {
  const ratio = Math.max(0, Math.min(1, (value - min) / Math.max(1e-9, max - min)));
  // The native thumb center travels from half a thumb inside each edge.
  const fill = `calc(${ratio * 100}% + ${7 - ratio * 14}px)`;
  return <input {...props} type="range" min={min} max={max} value={value}
    className={vertical ? "mixer-range vertical" : "mixer-range"}
    style={{ "--range-fill": fill } as CSSProperties} />;
}

type FaderProps = {
  label: string;
  unit: string;
  value: number;
  max: number;
  step: number;
  onChange: (value: number) => void;
};

export function MixerFader({ label, unit, value, max, step, onChange }: FaderProps) {
  return <div className="mixer-fader">
    <span>{label}</span>
    <MixerSlider aria-label={label} aria-valuetext={`${value}${unit}`}
      vertical min={0} max={max} step={step} value={Math.min(max, value)}
      onChange={event => onChange(Number(event.target.value))} />
    <label className="fader-value">
      <input aria-label={`${label}の数値`} type="number" min="0" max={unit === "%" ? 100 : 4294967295}
        step="1" value={value} onChange={event => {
          const next = Number(event.target.value);
          const limit = unit === "%" ? 100 : 4294967295;
          if (Number.isInteger(next) && next >= 0 && next <= limit) onChange(next);
        }} />
      <span>{unit}</span>
    </label>
  </div>;
}

const thresholds = [-48, -36, -30, -24, -18, -12, -9, -6, -3, -1];

export function ClipLevelMeter({ peak }: { peak: number }) {
  const db = peak > 0 ? Math.min(0, 20 * Math.log10(peak)) : -60;
  return <div className="clip-meter" role="meter" aria-label="クリップのピークレベル" aria-valuemin={-60}
    aria-valuemax={0} aria-valuenow={Math.max(-60, Math.round(db))}
    aria-valuetext={peak > 0 ? `${Math.round(db)} dBFS` : "無音"}>
    <span>レベル</span>
    <div className="clip-meter-leds" aria-hidden="true">
      {thresholds.map((threshold, index) => <i key={threshold}
        className={`${index >= 9 ? "red" : index >= 6 ? "yellow" : "green"}${db >= threshold ? " lit" : ""}`} />)}
    </div>
    <span>dBFS</span>
  </div>;
}
