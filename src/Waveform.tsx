import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Pad } from "./types";

type WaveformData = { durationSeconds: number; peaks: number[] };
export function Waveform({ directory, pad, onStart, disabled, marker = "start" }: { directory: string; pad: Pad; onStart: (seconds: number) => void; disabled: boolean; marker?: "start" | "end" }) {
  const [waveform, setWaveform] = useState<WaveformData | null>(null);
  const [error, setError] = useState("");
  const canvasRef = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let active = true;
    setWaveform(null); setError("");
    void invoke<WaveformData>("load_waveform", { directory, asset: pad.asset }).then(result => {
      if (active) setWaveform(result);
    }).catch(reason => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, [directory, pad.asset]);
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !waveform) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const { width, height } = canvas;
    ctx.clearRect(0, 0, width, height);
    ctx.fillStyle = "#101b27"; ctx.fillRect(0, 0, width, height);
    const start = Math.min(1, pad.startSeconds / waveform.durationSeconds) * width;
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
    ctx.fillStyle = "#f6cd77"; ctx.fillRect(start, 0, 2, height);
    if (pad.endSeconds !== null) {
      ctx.fillStyle = "#fac0cf"; ctx.fillRect(Math.min(end, width - 2), 0, 2, height);
    }
  }, [waveform, pad.startSeconds, pad.endSeconds]);
  if (error) return <p>波形を表示できません: {error}</p>;
  if (!waveform) return <p>波形を読み込み中…</p>;
  return <div className="waveform"><span>波形をクリックして{marker === "start" ? "開始" : "終了"}位置を設定</span><canvas ref={canvasRef} width={600} height={110} aria-label="音声波形。再生位置は数値入力でも変更できます" onClick={event => {
    if (disabled) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const position = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    if (marker === "end") {
      const seconds = Math.round(position * waveform.durationSeconds * 1000) / 1000;
      if (seconds > pad.startSeconds) onStart(Math.min(seconds, waveform.durationSeconds));
      return;
    }
    const limit = Math.min(waveform.durationSeconds, pad.endSeconds ?? waveform.durationSeconds);
    const seconds = Math.min(position * waveform.durationSeconds, Math.max(0, limit - 0.001));
    onStart(Math.round(seconds * 1000) / 1000);
  }} /><small>音源の長さ {waveform.durationSeconds.toFixed(2)} 秒</small></div>;
}

