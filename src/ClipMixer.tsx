import { MixerSlider } from "./MixerControls";
import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";

export function ClipMixer({ children, count }: { children: ReactNode; count: number }) {
  const track = useRef<HTMLDivElement>(null);
  const cards = useRef<HTMLDivElement>(null);
  const [cardWidth, setCardWidth] = useState(() => {
    const saved = Number(localStorage.getItem("mixer-card-width"));
    return saved >= 240 && saved <= 420 ? saved : 256;
  });
  const [zoom, setZoom] = useState<number | null>(null);
  const [size, setSize] = useState({ width: 0, height: 0, fit: 1, heightLimit: 1 });
  const scale = zoom === null ? size.fit : Math.min(zoom, size.heightLimit);

  useEffect(() => {
    const viewport = track.current;
    const content = cards.current;
    if (!viewport || !content) return;
    const measure = () => {
      const width = content.offsetWidth;
      const height = content.offsetHeight;
      const availableHeight = viewport.offsetHeight - 22;
      const availableWidth = viewport.clientWidth - 4;
      if (availableHeight < 40 || availableWidth < 40 || !width || !height) return;
      const heightLimit = Math.max(0.1, Math.min(1.5, availableHeight / height));
      const fit = Math.max(0.1, Math.min(1, availableWidth / width, heightLimit));
      setSize(previous => previous.width === width && previous.height === height &&
        previous.fit === fit && previous.heightLimit === heightLimit ? previous : { width, height, fit, heightLimit });
    };
    const observer = new ResizeObserver(measure);
    observer.observe(viewport);
    observer.observe(content);
    measure();
    return () => observer.disconnect();
  }, [count]);

  useEffect(() => {
    const viewport = track.current;
    if (!viewport) return;
    const wheel = (event: WheelEvent) => {
      if (event.ctrlKey || !event.deltaY || Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return;
      event.preventDefault();
      if (viewport.scrollWidth <= viewport.clientWidth) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.clientWidth : 1;
      viewport.scrollLeft += event.deltaY * unit;
    };
    viewport.addEventListener("wheel", wheel, { passive: false });
    return () => viewport.removeEventListener("wheel", wheel);
  }, []);

  return <section className="clip-mixer" aria-label="横1列ミキサー">
    <div className="mixer-toolbar actions">
      <button type="button" aria-pressed={zoom === null} onClick={() => setZoom(null)}>全体表示</button>
      <label className="master mixer-slider">表示倍率 <output>{Math.round(scale * 100)}%</output>
        <MixerSlider aria-label="表示倍率" min={10} max={Math.max(10, Math.round(size.heightLimit * 100))} value={Math.round(scale * 100)} onChange={event => setZoom(Number(event.target.value) / 100)} />
      </label>
      <label className="master mixer-slider">カード幅 <output>{cardWidth}px</output>
        <MixerSlider aria-label="カード幅" min={240} max={420} step="4" value={cardWidth} onChange={event => {
          const width = Number(event.target.value);
          setCardWidth(width);
          localStorage.setItem("mixer-card-width", String(width));
        }} />
      </label>
    </div>
    <div className="mixer-viewport" ref={track} tabIndex={0} aria-label="クリップ列">
      <div className="mixer-sized" style={{ width: Math.ceil(size.width * scale), height: Math.ceil(size.height * scale) }}>
        <div className="mixer-cards" ref={cards} style={{ transform: `scale(${scale})`, "--mixer-card-width": `${cardWidth}px` } as CSSProperties}>{children}</div>
      </div>
    </div>
  </section>;
}

export function MixerStrip({ controls, settings }: { controls: ReactNode; settings: ReactNode }) {
  return <section className="mixer-strip">
    {controls}
    {settings}
  </section>;
}

export function PadEditor({ children }: { children: ReactNode }) {
  const panel = useRef<HTMLElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(1);
  useEffect(() => {
    const viewport = panel.current;
    const editor = content.current;
    if (!viewport || !editor) return;
    const measure = () => {
      if (viewport.clientHeight < 40 || viewport.clientWidth < 40 || !editor.offsetHeight) return;
      setScale(Math.max(0.1, Math.min(1,
        (viewport.clientWidth - 28) / editor.offsetWidth,
        (viewport.clientHeight - 28) / editor.offsetHeight,
      )));
    };
    const observer = new ResizeObserver(measure);
    observer.observe(viewport);
    observer.observe(editor);
    measure();
    return () => observer.disconnect();
  }, []);
  return <aside className="pad-editor" ref={panel} aria-label="クリップ設定">
    <div className="pad-editor-content" ref={content} style={{ zoom: scale }}>{children}</div>
  </aside>;
}
