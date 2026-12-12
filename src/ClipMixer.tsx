import { useEffect, useRef, useState, type ReactNode } from "react";

export function ClipMixer({ children, count }: { children: ReactNode; count: number }) {
  const track = useRef<HTMLDivElement>(null);
  const cards = useRef<HTMLDivElement>(null);
  const [zoom, setZoom] = useState<number | null>(null);
  const [fit, setFit] = useState(1);
  const [heightLimit, setHeightLimit] = useState(1);
  const scale = zoom === null ? fit : Math.min(zoom, heightLimit);

  useEffect(() => {
    const viewport = track.current;
    const content = cards.current;
    if (!viewport || !content) return;
    const measure = () => {
      const heightScale = (viewport.offsetHeight - 20) / Math.max(1, content.offsetHeight);
      const widthScale = (viewport.clientWidth - 4) / Math.max(1, content.offsetWidth);
      setHeightLimit(Math.max(0.01, Math.min(1.5, heightScale)));
      setFit(Math.max(0.01, Math.min(1, widthScale, heightScale)));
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
      if (viewport.scrollWidth <= viewport.clientWidth) return;
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.clientWidth : 1;
      viewport.scrollLeft += event.deltaY * unit;
    };
    viewport.addEventListener("wheel", wheel, { passive: false });
    return () => viewport.removeEventListener("wheel", wheel);
  }, []);

  return <section className="clip-mixer" aria-label="横1列ミキサー">
    <div className="mixer-toolbar actions">
      <button type="button" aria-pressed={zoom === null} onClick={() => setZoom(null)}>全体表示</button>
      <label className="master">表示倍率 {Math.round(scale * 100)}%
        <input type="range" min="1" max={Math.max(1, Math.round(heightLimit * 100))} value={Math.round(scale * 100)} onChange={event => setZoom(Number(event.target.value) / 100)} />
      </label>
    </div>
    <div className="mixer-viewport" ref={track} tabIndex={0} aria-label="クリップ列">
      <div className="mixer-cards" ref={cards} style={{ zoom: scale }}>{children}</div>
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
    const measure = () => setScale(Math.max(0.01, Math.min(1,
      (viewport.clientWidth - 28) / Math.max(1, editor.offsetWidth),
      (viewport.clientHeight - 28) / Math.max(1, editor.offsetHeight),
    )));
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
