import { useEffect, useRef, useState, type PointerEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Pad } from "./types";

type WaveformData = { durationSeconds: number; peaks: number[] };
export function Waveform({ directory, pad, onStart, disabled, marker = "start", mixer = false, playhead, previewHead }: { directory: string; pad: Pad; onStart: (seconds: number) => void; disabled: boolean; marker?: "start" | "end"; mixer?: boolean; playhead?: number; previewHead?: number }) {
  const [waveform, setWaveform] = useState<WaveformData | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [dragPosition, setDragPosition] = useState<number | null>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let active = true;
    setWaveform(null); setError("");
    void invoke<WaveformData>("load_waveform", { directory, asset: pad.asset }).then(result => {
      if (active) setWaveform(result);
    }).catch(reason => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, [directory, pad.asset, retry]);
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !waveform) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const { width, height } = canvas;
    ctx.clearRect(0, 0, width, height);
    ctx.fillStyle = "#101b27"; ctx.fillRect(0, 0, width, height);
    const start = Math.min(1, (marker === "start" ? dragPosition ?? pad.startSeconds : pad.startSeconds) / waveform.durationSeconds) * width;
    const end = Math.min(1, (pad.endSeconds ?? waveform.durationSeconds) / waveform.durationSeconds) * width;
    ctx.fillStyle = "#203d4a"; ctx.fillRect(start, 0, Math.max(0, end - start), height);
    ctx.strokeStyle = "#80bfb8"; ctx.lineWidth = 1;
    ctx.beginPath();
    waveform.peaks.forEach((peak, index) => {
      const x = (index + 0.5) * width / waveform.peaks.length;
      const amplitude = Math.max(1, peak * (height / 2 - 4));
      ctx.moveTo(x, height / 2 - amplitude); ctx.lineTo(x, height / 2 + amplitude);
    });
    ctx.stroke();
    const fadeIn = pad.fadeInMs ?? (pad.kind === "bgm" ? pad.fadeMs : 0);
    const fadeOut = pad.kind === "bgm" && pad.looping ? 0 : pad.fadeOutMs ?? 0;
    const drawFade = (from: number, to: number, rising: boolean) => {
      if (to <= from) return;
      ctx.beginPath();
      ctx.moveTo(from, rising ? height : 0);
      ctx.lineTo(to, rising ? 0 : height);
      ctx.lineTo(rising ? from : to, 0);
      ctx.closePath();
      ctx.fillStyle = rising ? "rgba(246, 205, 119, .24)" : "rgba(250, 192, 207, .24)";
      ctx.fill();
      ctx.beginPath();
      ctx.moveTo(from, rising ? height : 0);
      ctx.lineTo(to, rising ? 0 : height);
      ctx.strokeStyle = rising ? "#f6cd77" : "#fac0cf";
      ctx.lineWidth = 2;
      ctx.stroke();
    };
    const fadePixels = (ms: number) => ms / 1000 / waveform.durationSeconds * width;
    if (fadeIn > 0 && end > start) {
      const span = fadePixels(fadeIn);
      ctx.save();
      ctx.beginPath();
      ctx.rect(start, 0, end - start, height);
      ctx.clip();
      drawFade(start, start + span, true);
      ctx.restore();
    }
    if (fadeOut > 0 && end > start) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(start, 0, end - start, height);
      ctx.clip();
      drawFade(end - fadePixels(fadeOut), end, false);
      ctx.restore();
    }
    if (!mixer) { ctx.fillStyle = "#f6cd77"; ctx.fillRect(start, 0, 2, height); }
    if (pad.endSeconds !== null) {
      ctx.fillStyle = "#fac0cf"; ctx.fillRect(Math.min(end, width - 2), 0, 2, height);
    }
  }, [waveform, pad.startSeconds, pad.endSeconds, dragPosition, marker, mixer, pad.kind, pad.looping, pad.fadeMs, pad.fadeInMs, pad.fadeOutMs]);

  function positionAt(event: PointerEvent<HTMLCanvasElement>) {
    if (!waveform) return null;
    const rect = event.currentTarget.getBoundingClientRect();
    if (!rect.width) return null;
    const fraction = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    const seconds = Math.round(fraction * waveform.durationSeconds * 1000) / 1000;
    if (marker === "end") return Math.max(pad.startSeconds + 0.001, Math.min(seconds, waveform.durationSeconds));
    const end = Math.min(waveform.durationSeconds, pad.endSeconds ?? waveform.durationSeconds);
    return Math.min(seconds, Math.max(0, end - 0.001));
  }

  const percent = (seconds: number) => `${Math.max(0, Math.min(100, seconds / (waveform?.durationSeconds || 1) * 100))}%`;
  return <div className={mixer ? "waveform mixer-waveform" : "waveform"}>
    <span className="waveform-caption">{mixer ? <><i className="waveform-marker-glyph" aria-hidden="true" />開始位置</> : `${marker === "start" ? "開始" : "終了"}位置を波形で選択`}</span>
    <div className="waveform-surface">
      <canvas ref={canvasRef} width={600} height={110} aria-label="音声波形。再生位置は数値入力でも変更できます"
        style={{ visibility: waveform ? "visible" : "hidden" }}
        onPointerDown={event => {
          if (disabled || !waveform || event.button !== 0 || !event.isPrimary) return;
          event.currentTarget.setPointerCapture(event.pointerId);
          setDragPosition(positionAt(event));
        }}
        onPointerMove={event => {
          if (!disabled && event.currentTarget.hasPointerCapture(event.pointerId)) setDragPosition(positionAt(event));
        }}
        onPointerUp={event => {
          if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
          const seconds = positionAt(event);
          setDragPosition(null);
          if (!disabled && seconds !== null && (marker !== "end" || seconds > pad.startSeconds)) onStart(seconds);
        }}
        onLostPointerCapture={() => setDragPosition(null)} />
      {mixer && waveform && <>
        <span className="waveform-start waveform-marker-glyph" aria-hidden="true" style={{ left: percent(dragPosition ?? pad.startSeconds) }} />
        {playhead !== undefined && <span className="waveform-playhead" title="会場再生位置" style={{ left: percent(playhead) }} />}
        {previewHead !== undefined && <span className="waveform-playhead preview" title="試聴位置" style={{ left: percent(previewHead) }} />}
      </>}
      {!waveform && <div className="waveform-placeholder" role="status" title={error || undefined}>
        {error ? <button type="button" disabled={disabled} onClick={() => { setError(""); setRetry(value => value + 1); }}>波形を再試行</button> : "読み込み中…"}
      </div>}
    </div>
    <small className="waveform-detail" title={error || undefined}>{waveform ? `長さ ${waveform.durationSeconds.toFixed(2)} 秒` : error || " "}</small>
  </div>;
}

