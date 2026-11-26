import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import "./App.css";

type Pad = { name: string; asset: string; kind: "bgm" | "effect"; color: "neutral" | "blue" | "green" | "amber" | "red" | "purple"; key: string | null; gain: number; startSeconds: number; endSeconds: number | null; looping: boolean; repeat: "ignore" | "restart"; fadeMs: number; enabled: boolean };
type OutputDevice = { backend: string; id: string; name: string; configurations: { channels: number; minSampleRate: number; maxSampleRate: number; sampleFormat: string }[] };
type PlaybackStatus = { failed: boolean; peak: number; playing: { page: number; pad: number; name: string; remainingSeconds: number; looping: boolean; bgm: boolean }[] };
type Page = { name: string; pads: (Pad | null)[] };
type Project = { version: number; name: string; pages: Page[] };

type WaveformData = { durationSeconds: number; peaks: number[] };
function Waveform({ directory, pad, onStart, disabled }: { directory: string; pad: Pad; onStart: (seconds: number) => void; disabled: boolean }) {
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
  }, [waveform, pad.startSeconds, pad.endSeconds]);
  if (error) return <p>波形を表示できません: {error}</p>;
  if (!waveform) return <p>波形を読み込み中…</p>;
  return <div className="waveform"><span>波形をクリックして開始位置を設定</span><canvas ref={canvasRef} width={600} height={110} aria-label="音声波形。開始位置は数値入力でも変更できます" onClick={event => {
    if (disabled) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const position = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    const limit = Math.min(waveform.durationSeconds, pad.endSeconds ?? waveform.durationSeconds);
    const seconds = Math.min(position * waveform.durationSeconds, Math.max(0, limit - 0.001));
    onStart(Math.round(seconds * 1000) / 1000);
  }} /><small>音源の長さ {waveform.durationSeconds.toFixed(2)} 秒</small></div>;
}

function App() {
  const [directory, setDirectory] = useState("");
  const [project, setProject] = useState<Project | null>(null);
  const [pageIndex, setPageIndex] = useState(0);
  const [selected, setSelected] = useState<number | null>(null);
  const [draft, setDraft] = useState<Pad | null>(null);
  const [saveState, setSaveState] = useState<"saved" | "pending" | "saving" | "error">("saved");
  const revision = useRef(0);
  const savedRevision = useRef(0);
  const draftRef = useRef<Pad | null>(null);
  const projectRef = useRef<Project | null>(null);
  const contextRef = useRef({ directory: "", page: 0, selected: null as number | null });
  const saveTask = useRef<Promise<void> | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [nameDialog, setNameDialog] = useState<{ kind: "project" | "page"; folder: string; value: string } | null>(null);
  const [outputs, setOutputs] = useState<OutputDevice[]>([]);
  const [outputId, setOutputId] = useState(() => localStorage.getItem("outputDeviceId") || "");
  const [showOutputs, setShowOutputs] = useState(false);
  const [firstChannel, setFirstChannel] = useState(() => Number(localStorage.getItem(`outputChannel:${localStorage.getItem("outputDeviceId") || ""}`) || "0"));
  const output = outputs.find(device => device.id === outputId);
  const channelCount = Math.max(0, ...(output?.configurations.map(config => config.channels) || []));
  const [monitorDeviceId, setMonitorDeviceId] = useState(() => localStorage.getItem("monitorDeviceId") || "");
  const [monitorFirstChannel, setMonitorFirstChannel] = useState(() => Number(localStorage.getItem(`monitorChannel:${localStorage.getItem("monitorDeviceId") || ""}`) || "0"));
  const [monitorGain, setMonitorGain] = useState(() => Number(localStorage.getItem("monitorGain") ?? "0.5"));
  const [monitorAppliedRate, setMonitorAppliedRate] = useState<number | null>(null);
  const [monitorStatus, setMonitorStatus] = useState<{ failed: boolean; playing: boolean; appliedRate: number | null } | null>(null);
  const monitorOutput = outputs.find(device => device.id === monitorDeviceId);
  const monitorChannelCount = Math.max(0, ...(monitorOutput?.configurations.map(config => config.channels) || []));
  const [playback, setPlayback] = useState<PlaybackStatus | null>(null);
  const [appliedRate, setAppliedRate] = useState<number | null>(null);
  const [padErrors, setPadErrors] = useState<Record<string, string>>({});
  const [master, setMaster] = useState(1);
  const [bgmGain, setBgmGain] = useState(1);
  const [effectGain, setEffectGain] = useState(1);
  const [mode, setMode] = useState<"prepare" | "rehearsal" | "live" | "stopped">("prepare");
  const previousMode = useRef<"rehearsal" | "live">("rehearsal");
  const [testPlayed, setTestPlayed] = useState(false);
  const [outputConfirmed, setOutputConfirmed] = useState(false);
  const generation = useRef<number | null>(null);
  const stopCount = useRef(0);
  const monitorEpoch = useRef(0);
  const page = project?.pages[pageIndex];
  contextRef.current = { directory, page: pageIndex, selected };

  function changeDraft(value: Pad) {
    draftRef.current = value;
    setDraft(value);
    revision.current += 1;
    setSaveState("pending");
  }
  function selectDraft(value: Pad | null) {
    draftRef.current = value;
    setDraft(value);
    revision.current = 0;
    savedRevision.current = 0;
    setSaveState("saved");
  }
  function flushDraft(): Promise<void> {
    if (saveTask.current) return saveTask.current;
    const task = (async () => {
      while (savedRevision.current < revision.current) {
        const version = revision.current;
        const currentDraft = draftRef.current;
        const context = contextRef.current;
        const currentProject = projectRef.current;
        if (!currentDraft || !currentProject || context.selected === null) throw new Error("保存対象が見つかりません");
        const next = structuredClone(currentProject);
        next.pages[context.page].pads[context.selected] = structuredClone(currentDraft);
        setSaveState("saving");
        try { await invoke("save_project", { directory: context.directory, project: next }); }
        catch (error) { setSaveState("error"); throw error; }
        projectRef.current = next;
        setProject(next);
        savedRevision.current = version;
      }
      setSaveState("saved");
    })();
    saveTask.current = task;
    void task.finally(() => { if (saveTask.current === task) saveTask.current = null; }).catch(() => {});
    return task;
  }
  useEffect(() => {
    if (saveState !== "pending") return;
    const timer = window.setTimeout(() => { void flushDraft().catch(error => setMessage(`自動保存できません: ${String(error)}`)); }, 600);
    return () => window.clearTimeout(timer);
  }, [draft, saveState]);

  async function stopAll() {
    stopCount.current += 1;
    generation.current = null;
    setMode(current => current === "prepare" ? current : "stopped");
    setMonitorActive(false);
    setPadErrors({});
    await Promise.all([
      invoke("stop_all").catch(error => setMessage(String(error))),
      invoke("stop_monitor").catch(() => {}),
    ]);
  }
  async function playPad(pageNumber: number, padNumber: number) {
    const token = generation.current;
    if (token === null) return;
    const key = `${pageNumber}-${padNumber}`;
    try {
      await invoke("play_pad", { page: pageNumber, pad: padNumber, generation: token });
      setPadErrors(current => { if (!(key in current)) return current; const next = { ...current }; delete next[key]; return next; });
    } catch (error) {
      setPadErrors(current => ({ ...current, [key]: String(error) }));
      setMessage(String(error));
    }
  }
  async function startPerformance() {
    if (!outputId) { setMessage("出力機器を選択してください。"); return; }
    await run(async () => {
      await flushDraft();
      setShowOutputs(false);
      const initialStopCount = stopCount.current;
      const rate = await invoke<number>("prepare_performance", { directory, deviceId: outputId, firstChannel });
      setAppliedRate(rate);
      if (stopCount.current !== initialStopCount) { await invoke("close_performance"); return; }
      await invoke("set_master", { gain: master });
      await invoke("set_group_gain", { bgm: true, gain: bgmGain });
      await invoke("set_group_gain", { bgm: false, gain: effectGain });
      const token = await invoke<number>("resume_performance");
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); await invoke("close_performance"); return; }
      generation.current = token; previousMode.current = "rehearsal"; setMode("rehearsal");
    });
  }
  async function resumePerformance() {
    await run(async () => {
      const initialStopCount = stopCount.current;
      const token = await invoke<number>("resume_performance");
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); return; }
      generation.current = token; setMode(previousMode.current);
    });
  }
  async function enterLive() {
    if (!outputConfirmed) { setMessage("出力設定でテスト音を確認してください。"); return; }
    await run(async () => {
      const expectedStopCount = stopCount.current + 1;
      await stopAll();
      if (stopCount.current !== expectedStopCount) return;
      const token = await invoke<number>("resume_performance");
      if (stopCount.current !== expectedStopCount) { await invoke("stop_all"); return; }
      generation.current = token; previousMode.current = "live"; setMode("live");
    });
  }
  async function leavePerformance() {
    monitorEpoch.current += 1;
    await stopAll();
    await invoke("close_performance");
    setMode("prepare");
  }
  useEffect(() => {
    function handleKey(event: KeyboardEvent) {
      if (event.key === "Escape") { event.preventDefault(); void stopAll(); return; }
      if ((mode !== "rehearsal" && mode !== "live") || event.repeat || event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return;
      const target = event.target as HTMLElement | null;
      if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
      project?.pages.forEach((currentPage, p) => currentPage.pads.forEach((pad, i) => {
        if (pad?.enabled && pad.key?.toLowerCase() === event.key.toLowerCase()) {
          event.preventDefault();
          if (event.shiftKey) { void auditionPad(p, i); } else { void playPad(p, i); }
        }
      }));
    }
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [mode, project]);
  useEffect(() => {
    if (mode === "prepare") { setPlayback(null); return; }
    let active = true;
    const epoch = monitorEpoch.current;
    const timer = window.setInterval(() => { void invoke<PlaybackStatus>("performance_status").then(status => {
      if (!active || epoch !== monitorEpoch.current) return;
      setPlayback(status);
      if (status.failed) { generation.current = null; setOutputConfirmed(false); setTestPlayed(false); setMode("stopped"); setMessage("出力機器に異常があります。準備画面に戻り、出力先を確認してください。"); }
    }).catch(error => { if (active && epoch === monitorEpoch.current) setMessage(String(error)); }); }, 150);
    return () => { active = false; window.clearInterval(timer); };
  }, [mode]);

  async function run(action: () => Promise<void>) {
    setBusy(true); setMessage("");
    try { await action(); } catch (error) { setMessage(String(error)); } finally { setBusy(false); }
  }

  async function refreshOutputs() {
    await run(async () => {
      const devices = await invoke<OutputDevice[]>("list_outputs");
      setOutputs(devices);
      setShowOutputs(true);
    });
  }

  const monitorConflict = useMemo(() => {
    if (!monitorDeviceId) return false;
    if (monitorFirstChannel % 2 !== 0) return true;
    if (outputId && outputId === monitorDeviceId && firstChannel === monitorFirstChannel) return true;
    return false;
  }, [monitorDeviceId, monitorFirstChannel, outputId, firstChannel]);

  async function startMonitorTest() {
    if (!monitorDeviceId) { setMessage("試聴用機器を選択してください。"); return; }
    if (monitorConflict) { setMessage("試聴用チャンネルは会場用と重なっています。"); return; }
    await run(async () => {
      const rate = await invoke<number>("start_monitor_test", { deviceId: monitorDeviceId, firstChannel: monitorFirstChannel, gain: monitorGain });
      setMonitorAppliedRate(rate);
      setMonitorActive(true);
      setMessage(`試聴の出力 ${monitorFirstChannel + 1}–${monitorFirstChannel + 2} でテスト音を再生します（適用 ${rate} Hz）。`);
    });
  }

  async function startAudition() {
    if (!draft?.asset || !directory) { setMessage("試聴する音源がありません。"); return; }
    if (!monitorDeviceId) { setMessage("試聴用機器を選択してください。"); return; }
    if (monitorConflict) { setMessage("試聴用チャンネルは会場用と重なっています。"); return; }
    await run(async () => {
      await flushDraft();
      const rate = await invoke<number>("start_audition", {
        directory,
        asset: draft.asset,
        startSeconds: draft.startSeconds,
        endSeconds: draft.endSeconds,
        deviceId: monitorDeviceId,
        firstChannel: monitorFirstChannel,
        gain: monitorGain,
      });
      setMonitorAppliedRate(rate);
      setMonitorActive(true);
      setMessage(`「${draft.name}」を開始位置から試聴しています（適用 ${rate} Hz）。`);
    });
  }

  async function stopMonitor() {
    setMonitorActive(false);
    await invoke("stop_monitor").catch(error => setMessage(String(error)));
  }

  /// Rehearsal/live: audition a specific pad on the monitor (Shift+click or Shift+key),
  /// independent of the venue playback, so the operator can check a cue on headphones.
  async function auditionPad(pageNumber: number, padNumber: number) {
    const pad = projectRef.current?.pages[pageNumber]?.pads[padNumber];
    if (!pad?.asset || !directory) { setMessage("試聴する音源がありません。"); return; }
    if (!monitorDeviceId) { setMessage("試聴には出力設定で試聴用機器を選んでください。"); return; }
    if (monitorConflict) { setMessage("試聴用チャンネルは会場用と重なっています。"); return; }
    await run(async () => {
      const rate = await invoke<number>("start_audition", {
        directory,
        asset: pad.asset,
        startSeconds: pad.startSeconds,
        endSeconds: pad.endSeconds,
        deviceId: monitorDeviceId,
        firstChannel: monitorFirstChannel,
        gain: monitorGain,
      });
      setMonitorAppliedRate(rate);
      setMonitorActive(true);
      setMessage(`「${pad.name}」を試聴出力で再生しています（適用 ${rate} Hz）。`);
    });
  }

  const [monitorActive, setMonitorActive] = useState(false);
  useEffect(() => {
    if (!monitorActive) { setMonitorStatus(null); return; }
    let active = true;
    const timer = window.setInterval(() => {
      void invoke<{ failed: boolean; playing: boolean; appliedRate: number | null }>("monitor_status").then(status => {
        if (!active) return;
        setMonitorStatus(status);
        if (status.failed) {
          setMonitorActive(false);
          setMessage("試聴出力の機器が切断されました。会場出力は継続中です。試聴先を確認して再試行してください。");
        } else if (!status.playing) {
          setMonitorActive(false);
        }
      }).catch(() => {});
    }, 300);
    return () => { active = false; window.clearInterval(timer); };
  }, [monitorActive]);

  async function chooseProject(create: boolean) {
    await run(async () => {
      await flushDraft();
      const folder = await open({ directory: true, multiple: false, title: create ? "新規プロジェクトの保存先" : "プロジェクトを開く" });
      if (!folder) return;
      if (create) { setNameDialog({ kind: "project", folder, value: "新しい公演" }); return; }
      const next = await invoke<Project>("open_project", { directory: folder });
      projectRef.current = next; setDirectory(folder); setProject(next); setPageIndex(0); setSelected(null); selectDraft(null);
      const missing = await invoke<string[]>("check_assets", { directory: folder, project: next });
      if (missing.length) setMessage(`音源が見つかりません: ${missing.join("、")}`);
    });
  }

  async function persist(next: Project) {
    await invoke("save_project", { directory, project: next });
    projectRef.current = next;
    setProject(next);
  }

  async function editPad(index: number) {
    try { await flushDraft(); setSelected(index); selectDraft(page?.pads[index] ? { ...page.pads[index]! } : null); }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }
  async function selectPage(index: number) {
    try { await flushDraft(); setPageIndex(index); setSelected(null); selectDraft(null); }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }

  async function importPad() {
    if (selected === null || !project || !page) return;
    await run(async () => {
      await flushDraft();
      const source = await open({ multiple: false, filters: [{ name: "音声", extensions: ["wav", "mp3"] }] });
      if (!source) return;
      const asset = await invoke<string>("import_audio", { directory, source });
      const name = source.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "") || "音源";
      changeDraft({ name, asset, kind: "effect", color: "neutral", key: null, gain: 1, startSeconds: 0, endSeconds: null, looping: false, repeat: "ignore", fadeMs: 500, enabled: true });
      setMessage("音源を取り込みました。");
    });
  }

  async function savePad(remove = false) {
    if (!projectRef.current || selected === null) return;
    await run(async () => {
      await flushDraft();
      if (remove && projectRef.current) {
        const next = structuredClone(projectRef.current);
        next.pages[pageIndex].pads[selected] = null;
        await persist(next);
        selectDraft(null);
      }
      setMessage("保存しました");
    });
  }

  async function submitName() {
    if (!nameDialog?.value.trim()) return;
    const { kind, folder, value } = nameDialog;
    await run(async () => {
      if (kind === "project") {
        const next = await invoke<Project>("create_project", { directory: folder, name: value.trim() });
        projectRef.current = next; setDirectory(folder); setProject(next); setPageIndex(0); setSelected(null); selectDraft(null);
      } else {
        await flushDraft();
        const next = structuredClone(projectRef.current!);
        next.pages.push({ name: value.trim(), pads: Array(16).fill(null) });
        await persist(next); setPageIndex(next.pages.length - 1); setSelected(null); selectDraft(null);
      }
      setNameDialog(null);
    });
  }
  async function addPage() {
    try { await flushDraft(); setNameDialog({ kind: "page", folder: directory, value: "新しいページ" }); }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }


  return <main>
    <header><div><h1>Audio Clip DJ</h1><span className="status">{mode === "prepare" ? "準備モード" : mode === "rehearsal" ? "リハーサル" : mode === "live" ? "本番中" : "全停止中"}</span></div><div className="actions"><button className="emergency" onClick={stopAll}>全停止 Esc</button><button disabled={busy || mode !== "prepare"} onClick={refreshOutputs}>出力機器</button><button disabled={busy || mode !== "prepare"} onClick={() => chooseProject(true)}>新規作成</button><button disabled={busy || mode !== "prepare"} onClick={() => chooseProject(false)}>開く</button></div></header>
    <div className="notice">再生・試聴・全停止は実装済みです。遅延・機器の切断・復帰を含む実機での受け入れ検証は完了していません。</div>
    {showOutputs && <section className="output-settings"><h2>出力機器</h2><p>このコンピュータで使う会場用機器と試聴用機器を選択します。サンプルレートとバッファは機器の推奨値が初期値となり、実際に適用したサンプルレートを再生開始後に表示します。</p><label>出力先<select value={outputId} onChange={e => { setOutputConfirmed(false); setTestPlayed(false); setOutputId(e.target.value); localStorage.setItem("outputDeviceId", e.target.value); setFirstChannel(Number(localStorage.getItem(`outputChannel:${e.target.value}`) || "0")); }}><option value="">選択してください</option><option disabled value="wasapi-exclusive-unavailable">WASAPI 排他（開発中）</option>{outputId && !outputs.some(device => device.id === outputId) && <option value={outputId}>保存した機器が見つかりません</option>}{outputs.map(device => <option key={device.id} value={device.id}>{device.backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : device.backend} / {device.name}</option>)}</select></label>{output && <label>会場用チャンネル<select value={firstChannel} onChange={e => { const value = Number(e.target.value); setOutputConfirmed(false); setTestPlayed(false); setFirstChannel(value); localStorage.setItem(`outputChannel:${outputId}`, String(value)); }}>{!Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).includes(firstChannel) && <option value={firstChannel}>保存したチャンネルが見つかりません</option>}{Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).map(channel => <option key={channel} value={channel}>出力 {channel + 1}–{channel + 2}</option>)}</select></label>}{outputs.filter(device => device.id === outputId).map(device => <p key={device.id}>対応形式 {device.configurations.map(config => `${config.channels}ch ${config.minSampleRate}–${config.maxSampleRate} Hz ${config.sampleFormat}`).join(" / ") || "取得できません"}</p>)}<button disabled={busy || !outputs.some(device => device.id === outputId)} onClick={() => run(async () => { await invoke("start_output_test", { deviceId: outputId, firstChannel }); setTestPlayed(true); setOutputConfirmed(false); setMessage(`選択した機器の出力 ${firstChannel + 1}–${firstChannel + 2} でテスト音を1秒間再生します。`); })}>テスト音を再生</button> <label className="check"><input type="checkbox" disabled={!testPlayed} checked={outputConfirmed} onChange={event => setOutputConfirmed(event.target.checked)} />選択した会場用出力でテスト音を確認した</label><button onClick={() => invoke("stop_output_test")}>テスト音を停止</button> <button disabled={busy} onClick={refreshOutputs}>再検出</button> <div className="monitor-settings"><h3>試聴出力</h3><p>会場と重ならない端子で音源を試聴できます。試聴の機器が切れても会場出力は継続します。</p><label>試聴用機器<select value={monitorDeviceId} onChange={e => { setMonitorDeviceId(e.target.value); localStorage.setItem("monitorDeviceId", e.target.value); setMonitorFirstChannel(Number(localStorage.getItem(`monitorChannel:${e.target.value}`) || "0")); setMonitorAppliedRate(null); setMonitorStatus(null); }}><option value="">未選択</option>{outputs.map(device => <option key={device.id} value={device.id}>{device.backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : device.backend} / {device.name}</option>)}</select></label>{monitorOutput && <label>試聴用チャンネル<select value={monitorFirstChannel} onChange={e => { setMonitorFirstChannel(Number(e.target.value)); localStorage.setItem(`monitorChannel:${monitorDeviceId}`, String(e.target.value)); setMonitorAppliedRate(null); }}><option value="">選択してください</option>{Array.from({ length: Math.floor(monitorChannelCount / 2) }, (_, index) => index * 2).map(channel => <option key={channel} value={channel}>{outputId === monitorDeviceId && channel === firstChannel ? `出力 ${channel + 1}–${channel + 2}（会場使用中）` : `出力 ${channel + 1}–${channel + 2}`}</option>)}</select></label>}{monitorConflict && <p className="conflict" role="alert">試聴用チャンネルは会場用チャンネルと重なっています。別の端子を選択してください。</p>}{!monitorConflict && monitorFirstChannel % 2 !== 0 && <p className="conflict" role="alert">ステレオのチャンネルペアを選択してください。</p>}<label className="master">試聴音量 {Math.round(monitorGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={monitorGain} onChange={e => { const value = Number(e.target.value); setMonitorGain(value); localStorage.setItem("monitorGain", String(value)); }} /></label>{monitorAppliedRate !== null && <small>試聴の適用サンプルレート {monitorAppliedRate} Hz</small>}{monitorStatus?.failed && <small className="conflict">試聴出力に異常があります（会場出力は継続中）</small>}<button disabled={busy || !monitorDeviceId || monitorConflict} onClick={() => void startMonitorTest()}>試聴のテスト音を再生</button>{monitorActive && <button disabled={busy} onClick={() => void stopMonitor()}>試聴を停止</button>}<button onClick={() => setShowOutputs(false)}>閉じる</button></div></section>}
    {nameDialog && <div className="modal-backdrop"><form className="modal" onSubmit={event => { event.preventDefault(); void submitName(); }}><h2>{nameDialog.kind === "project" ? "プロジェクト名" : "ページ名"}</h2><label>名前<input autoFocus value={nameDialog.value} onChange={event => setNameDialog({ ...nameDialog, value: event.target.value })} /></label><div className="actions"><button type="submit" className="primary" disabled={busy || !nameDialog.value.trim()}>作成</button><button type="button" disabled={busy} onClick={() => setNameDialog(null)}>キャンセル</button></div></form></div>}
    {message && <div className="message" role="status">{message}</div>}
    {!project ? <section className="empty"><h2>プロジェクトを開く</h2><p>公演ごとにフォルダを作成し、音源とパッドの設定を保存します。</p><button onClick={() => chooseProject(true)} disabled={busy}>新規プロジェクト</button></section> : <>
      <div className="transport">{mode === "prepare" ? <button disabled={busy} className="primary" onClick={startPerformance}>リハーサルを開始</button> : <><button disabled={busy || mode !== "stopped"} onClick={resumePerformance}>操作を再開</button><button disabled={mode !== "rehearsal" && mode !== "live"} onClick={() => { const token = generation.current; if (token !== null) void invoke("stop_bgm", { generation: token }).catch(error => setMessage(String(error))); }}>BGM停止</button><button disabled={busy || mode !== "rehearsal"} onClick={enterLive}>本番開始</button><button disabled={busy} onClick={leavePerformance}>準備画面に戻る</button></>}<span>出力先 {outputs.find(device => device.id === outputId)?.name || (outputId ? "選択済み" : "未選択")}{outputId ? ` / 出力 ${firstChannel + 1}–${firstChannel + 2}` : ""}{appliedRate !== null ? ` / ${appliedRate} Hz` : ""}</span>{mode !== "prepare" && <><label className="master">マスター {Math.round(master * 100)}%<input type="range" min="0" max="1" step="0.01" value={master} onChange={e => { const value = Number(e.target.value); setMaster(value); void invoke("set_master", { gain: value }).catch(error => setMessage(String(error))); }} /></label><label className="master">BGM {Math.round(bgmGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={bgmGain} onChange={e => { const value = Number(e.target.value); setBgmGain(value); void invoke("set_group_gain", { bgm: true, gain: value }).catch(error => setMessage(String(error))); }} /></label><label className="master">効果音 {Math.round(effectGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={effectGain} onChange={e => { const value = Number(e.target.value); setEffectGain(value); void invoke("set_group_gain", { bgm: false, gain: value }).catch(error => setMessage(String(error))); }} /></label><meter min="0" max="1" value={playback?.peak ?? 0} aria-label="出力レベル" /></>}</div>
      <div className="toolbar"><div><strong>{project.name}</strong><small>{directory}</small></div><div className="tabs">{project.pages.map((p, i) => <button disabled={busy} className={i === pageIndex ? "active" : ""} key={i} onClick={() => void selectPage(i)}>{p.name}</button>)}<button disabled={busy || mode !== "prepare"} onClick={addPage}>＋ ページ</button></div></div>
      <div className="workspace"><div className="grid">{page?.pads.map((pad, i) => <button key={i} data-color={pad?.color ?? "neutral"} title={padErrors[`${pageIndex}-${i}`] || undefined} className={`pad ${selected === i ? "selected" : ""} ${pad ? "filled" : ""} ${(mode === "rehearsal" || mode === "live") && playback?.playing.some(voice => voice.page === pageIndex && voice.pad === i) ? "playing" : ""} ${padErrors[`${pageIndex}-${i}`] ? "error" : ""}`} onClick={event => { if (mode === "prepare") { void editPad(i); } else if (event.shiftKey) { void auditionPad(pageIndex, i); } else { void playPad(pageIndex, i); } }} disabled={busy || mode === "stopped" || ((mode === "rehearsal" || mode === "live") && !pad?.enabled)}><span>{(mode === "rehearsal" || mode === "live") && playback?.playing.some(voice => voice.page === pageIndex && voice.pad === i) ? "再生中" : pad?.kind === "bgm" ? "BGM" : pad ? "効果音" : "空き"}</span><strong>{pad?.name || "音源を追加"}</strong><small>{pad?.key || "キー未設定"}</small>{padErrors[`${pageIndex}-${i}`] && <em className="pad-error">{padErrors[`${pageIndex}-${i}`]}</em>}</button>)}</div>
      <aside><h2>{mode === "prepare" ? "パッド設定" : "再生操作"}</h2>{mode !== "prepare" ? <><p>パッドまたは割り当てたキーで再生します。Shift+パッド（またはShift+キー）で試聴出力へ、Escで全停止します。</p><h3>再生中のBGM</h3>{playback?.playing.filter(voice => voice.bgm).map(voice => <p key={`${voice.page}-${voice.pad}`}><strong>{voice.name}</strong>{voice.looping && <span className="loop-badge">ループ</span>}<br />{voice.looping ? <small>繰り返し再生中</small> : <span className={voice.remainingSeconds <= 10 ? "bgm-near-end" : ""}>残り {Math.ceil(voice.remainingSeconds)} 秒</span>}</p>)}{!playback?.playing.some(voice => voice.bgm) && <p>再生なし</p>}</> : <>{selected === null ? <p>パッドを選択してください。</p> : <><p>位置 {selected + 1}</p><button disabled={busy} onClick={importPad}>{draft ? "音源を差し替え" : "音源を取り込む"}</button>{draft && <fieldset disabled={busy} className="form">
        <label>名前<input value={draft.name} onChange={e => changeDraft({ ...draft, name: e.target.value })} /></label>
        <label>種別<select value={draft.kind} onChange={e => changeDraft({ ...draft, kind: e.target.value as Pad["kind"] })}><option value="effect">効果音</option><option value="bgm">BGM</option></select></label>
        <label>色<select value={draft.color ?? "neutral"} onChange={e => changeDraft({ ...draft, color: e.target.value as Pad["color"] })}><option value="neutral">標準</option><option value="blue">青</option><option value="green">緑</option><option value="amber">黄</option><option value="red">赤</option><option value="purple">紫</option></select></label>
        {draft.kind === "effect" && <label>再生中にもう一度押したとき<select value={draft.repeat ?? "ignore"} onChange={e => changeDraft({ ...draft, repeat: e.target.value as Pad["repeat"] })}><option value="ignore">再生中は無視</option><option value="restart">頭から再生し直す</option></select></label>}
        <label>キー<input value={draft.key ?? ""} maxLength={1} onChange={e => changeDraft({ ...draft, key: e.target.value || null })} /></label>
        <label>音量 {Math.round(draft.gain * 100)}%<input type="range" min="0" max="1" step="0.01" value={draft.gain} onChange={e => changeDraft({ ...draft, gain: Number(e.target.value) })} /></label>
        <Waveform directory={directory} pad={draft} disabled={busy} onStart={startSeconds => changeDraft({ ...draft, startSeconds })} />
        <div className="audition"><button disabled={busy || !monitorDeviceId || monitorConflict} onClick={() => void startAudition()}>試聴（開始位置から）</button>{monitorActive && <button disabled={busy} onClick={() => void stopMonitor()}>試聴を停止</button>}{!monitorDeviceId && <small>試聴には出力設定で試聴用機器と端子を選べます</small>}{monitorConflict && <small className="conflict">試聴用チャンネルが会場と重なっています</small>}</div>
        <label>開始位置（秒）<input type="number" min="0" step="0.1" value={draft.startSeconds} onChange={e => changeDraft({ ...draft, startSeconds: Number(e.target.value) })} /></label>
        <label>終了位置（秒、空欄は最後まで）<input type="number" min="0" step="0.1" value={draft.endSeconds ?? ""} onChange={e => changeDraft({ ...draft, endSeconds: e.target.value === "" ? null : Number(e.target.value) })} /></label>
        <label>フェード（ミリ秒）<input type="number" min="0" value={draft.fadeMs} onChange={e => changeDraft({ ...draft, fadeMs: Number(e.target.value) })} /></label>
        <label className="check"><input type="checkbox" checked={draft.looping} onChange={e => changeDraft({ ...draft, looping: e.target.checked })} />ループ</label>
        <label className="check"><input type="checkbox" checked={draft.enabled} onChange={e => changeDraft({ ...draft, enabled: e.target.checked })} />有効</label>
        <p className="save-state" role="status">{saveState === "saved" ? "保存済み" : saveState === "pending" ? "変更を保存待ち" : saveState === "saving" ? "保存中" : "保存に失敗しました。設定を修正して再試行してください"}</p><div className="actions"><button className="primary" disabled={busy} onClick={() => savePad()}>今すぐ保存</button><button disabled={busy} onClick={() => savePad(true)}>パッドを消去</button></div>
      </fieldset>}</>}</>}</aside></div></>}
  </main>;
}
export default App;
