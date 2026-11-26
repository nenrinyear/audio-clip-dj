import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import "./App.css";

type Pad = { name: string; asset: string; kind: "bgm" | "effect"; key: string | null; gain: number; startSeconds: number; endSeconds: number | null; looping: boolean; fadeMs: number; enabled: boolean };
type OutputDevice = { backend: string; id: string; name: string; configurations: { channels: number; minSampleRate: number; maxSampleRate: number; sampleFormat: string }[] };
type PlaybackStatus = { failed: boolean; peak: number; playing: { page: number; pad: number; name: string; remainingSeconds: number; looping: boolean; bgm: boolean }[] };
type Page = { name: string; pads: (Pad | null)[] };
type Project = { version: number; name: string; pages: Page[] };

function App() {
  const [directory, setDirectory] = useState("");
  const [project, setProject] = useState<Project | null>(null);
  const [pageIndex, setPageIndex] = useState(0);
  const [selected, setSelected] = useState<number | null>(null);
  const [draft, setDraft] = useState<Pad | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [outputs, setOutputs] = useState<OutputDevice[]>([]);
  const [outputId, setOutputId] = useState(() => localStorage.getItem("outputDeviceId") || "");
  const [showOutputs, setShowOutputs] = useState(false);
  const [firstChannel, setFirstChannel] = useState(() => Number(localStorage.getItem(`outputChannel:${localStorage.getItem("outputDeviceId") || ""}`) || "0"));
  const output = outputs.find(device => device.id === outputId);
  const channelCount = Math.max(0, ...(output?.configurations.map(config => config.channels) || []));
  const [playback, setPlayback] = useState<PlaybackStatus | null>(null);
  const [master, setMaster] = useState(1);
  const [mode, setMode] = useState<"prepare" | "running" | "stopped">("prepare");
  const generation = useRef<number | null>(null);
  const stopCount = useRef(0);
  const page = project?.pages[pageIndex];

  async function stopAll() {
    stopCount.current += 1;
    generation.current = null;
    setMode(current => current === "prepare" ? current : "stopped");
    await invoke("stop_all").catch(error => setMessage(String(error)));
  }
  async function playPad(pageNumber: number, padNumber: number) {
    const token = generation.current;
    if (token === null) return;
    try { await invoke("play_pad", { page: pageNumber, pad: padNumber, generation: token }); }
    catch (error) { setMessage(String(error)); }
  }
  async function startPerformance() {
    if (!outputId) { setMessage("出力機器を選択してください。"); return; }
    await run(async () => {
      setShowOutputs(false);
      const initialStopCount = stopCount.current;
      await invoke("prepare_performance", { directory, deviceId: outputId, firstChannel });
      if (stopCount.current !== initialStopCount) { await invoke("close_performance"); return; }
      await invoke("set_master", { gain: master });
      const token = await invoke<number>("resume_performance");
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); await invoke("close_performance"); return; }
      generation.current = token; setMode("running");
    });
  }
  async function resumePerformance() {
    await run(async () => {
      const initialStopCount = stopCount.current;
      const token = await invoke<number>("resume_performance");
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); return; }
      generation.current = token; setMode("running");
    });
  }
  async function leavePerformance() {
    await stopAll();
    await invoke("close_performance");
    setMode("prepare");
  }
  useEffect(() => {
    function handleKey(event: KeyboardEvent) {
      if (event.key === "Escape") { event.preventDefault(); void stopAll(); return; }
      if (mode !== "running" || event.repeat || event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return;
      const target = event.target as HTMLElement | null;
      if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
      project?.pages.forEach((currentPage, p) => currentPage.pads.forEach((pad, i) => {
        if (pad?.enabled && pad.key?.toLowerCase() === event.key.toLowerCase()) { event.preventDefault(); void playPad(p, i); }
      }));
    }
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [mode, project]);
  useEffect(() => {
    if (mode === "prepare") { setPlayback(null); return; }
    let active = true;
    const timer = window.setInterval(() => { void invoke<PlaybackStatus>("performance_status").then(status => {
      if (!active) return;
      setPlayback(status);
      if (status.failed) { generation.current = null; setMode("stopped"); setMessage("出力機器に異常があります。準備画面に戻り、出力先を確認してください。"); }
    }).catch(error => { if (active) setMessage(String(error)); }); }, 150);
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

  async function chooseProject(create: boolean) {
    await run(async () => {
      const folder = await open({ directory: true, multiple: false, title: create ? "新規プロジェクトの保存先" : "プロジェクトを開く" });
      if (!folder) return;
      const name = create ? window.prompt("プロジェクト名", "新しい公演") : null;
      if (create && !name?.trim()) return;
      const next = await invoke<Project>(create ? "create_project" : "open_project", create ? { directory: folder, name: name!.trim() } : { directory: folder });
      setDirectory(folder); setProject(next); setPageIndex(0); setSelected(null); setDraft(null);
      const missing = await invoke<string[]>("check_assets", { directory: folder, project: next });
      if (missing.length) setMessage(`音源が見つかりません: ${missing.join("、")}`);
    });
  }

  async function persist(next: Project) {
    await invoke("save_project", { directory, project: next });
    setProject(next);
  }

  function editPad(index: number) { setSelected(index); setDraft(page?.pads[index] ? { ...page.pads[index]! } : null); }

  async function importPad() {
    if (selected === null || !project || !page) return;
    await run(async () => {
      const source = await open({ multiple: false, filters: [{ name: "音声", extensions: ["wav", "mp3"] }] });
      if (!source) return;
      const asset = await invoke<string>("import_audio", { directory, source });
      const name = source.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "") || "音源";
      setDraft({ name, asset, kind: "effect", key: null, gain: 1, startSeconds: 0, endSeconds: null, looping: false, fadeMs: 500, enabled: true });
      setMessage("音源を取り込みました。設定を保存してください。");
    });
  }

  async function savePad(remove = false) {
    if (!project || selected === null || (!draft && !remove)) return;
    await run(async () => {
      const next: Project = structuredClone(project);
      next.pages[pageIndex].pads[selected] = remove ? null : draft;
      await persist(next); setDraft(remove ? null : draft); setMessage("保存しました");
    });
  }

  async function addPage() {
    if (!project) return;
    const name = window.prompt("ページ名", "新しいページ")?.trim();
    if (!name) return;
    await run(async () => {
      const next = structuredClone(project);
      next.pages.push({ name, pads: Array(16).fill(null) });
      await persist(next); setPageIndex(next.pages.length - 1); setSelected(null); setDraft(null);
    });
  }

  return <main>
    <header><div><h1>Audio Clip DJ</h1><span className="status">{mode === "prepare" ? "準備モード" : mode === "running" ? "リハーサル" : "全停止中"}</span></div><div className="actions"><button className="emergency" onClick={stopAll}>全停止 Esc</button><button disabled={busy || mode !== "prepare"} onClick={refreshOutputs}>出力機器</button><button disabled={busy || mode !== "prepare"} onClick={() => chooseProject(true)}>新規作成</button><button disabled={busy || mode !== "prepare"} onClick={() => chooseProject(false)}>開く</button></div></header>
    <div className="notice">リハーサル再生を実装中です。出力の切断・復帰を含む実機検証は完了していません。</div>
    {showOutputs && <section className="output-settings"><h2>出力機器</h2><p>このコンピュータで使う機器を選択します。出力の再生機能は開発中です。</p><label>出力先<select value={outputId} onChange={e => { setOutputId(e.target.value); localStorage.setItem("outputDeviceId", e.target.value); setFirstChannel(Number(localStorage.getItem(`outputChannel:${e.target.value}`) || "0")); }}><option value="">選択してください</option><option disabled value="wasapi-exclusive-unavailable">WASAPI 排他（開発中）</option>{outputId && !outputs.some(device => device.id === outputId) && <option value={outputId}>保存した機器が見つかりません</option>}{outputs.map(device => <option key={device.id} value={device.id}>{device.backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : device.backend} / {device.name}</option>)}</select></label>{output && <label>会場用チャンネル<select value={firstChannel} onChange={e => { const value = Number(e.target.value); setFirstChannel(value); localStorage.setItem(`outputChannel:${outputId}`, String(value)); }}>{!Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).includes(firstChannel) && <option value={firstChannel}>保存したチャンネルが見つかりません</option>}{Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).map(channel => <option key={channel} value={channel}>出力 {channel + 1}–{channel + 2}</option>)}</select></label>}{outputs.filter(device => device.id === outputId).map(device => <p key={device.id}>対応形式 {device.configurations.map(config => `${config.channels}ch ${config.minSampleRate}–${config.maxSampleRate} Hz ${config.sampleFormat}`).join(" / ") || "取得できません"}</p>)}<button disabled={busy || !outputs.some(device => device.id === outputId)} onClick={() => run(async () => { await invoke("start_output_test", { deviceId: outputId, firstChannel }); setMessage(`選択した機器の出力 ${firstChannel + 1}–${firstChannel + 2} でテスト音を1秒間再生します。`); })}>テスト音を再生</button> <button onClick={() => invoke("stop_output_test")}>テスト音を停止</button> <button disabled={busy} onClick={refreshOutputs}>再検出</button> <button onClick={() => setShowOutputs(false)}>閉じる</button></section>}
    {message && <div className="message" role="status">{message}</div>}
    {!project ? <section className="empty"><h2>プロジェクトを開く</h2><p>公演ごとにフォルダを作成し、音源とパッドの設定を保存します。</p><button onClick={() => chooseProject(true)} disabled={busy}>新規プロジェクト</button></section> : <>
      <div className="transport">{mode === "prepare" ? <button disabled={busy} className="primary" onClick={startPerformance}>リハーサルを開始</button> : <><button disabled={busy || mode !== "stopped"} onClick={resumePerformance}>操作を再開</button><button disabled={mode !== "running"} onClick={() => { const token = generation.current; if (token !== null) void invoke("stop_bgm", { generation: token }).catch(error => setMessage(String(error))); }}>BGM停止</button><button disabled={busy} onClick={leavePerformance}>準備画面に戻る</button></>}<span>出力先 {outputs.find(device => device.id === outputId)?.name || (outputId ? "選択済み" : "未選択")}{outputId ? ` / 出力 ${firstChannel + 1}–${firstChannel + 2}` : ""}</span>{mode !== "prepare" && <><label className="master">マスター {Math.round(master * 100)}%<input type="range" min="0" max="1" step="0.01" value={master} onChange={e => { const value = Number(e.target.value); setMaster(value); void invoke("set_master", { gain: value }).catch(error => setMessage(String(error))); }} /></label><meter min="0" max="1" value={playback?.peak ?? 0} aria-label="出力レベル" /></>}</div>
      <div className="toolbar"><div><strong>{project.name}</strong><small>{directory}</small></div><div className="tabs">{project.pages.map((p, i) => <button className={i === pageIndex ? "active" : ""} key={i} onClick={() => { setPageIndex(i); setSelected(null); setDraft(null); }}>{p.name}</button>)}<button disabled={busy || mode !== "prepare"} onClick={addPage}>＋ ページ</button></div></div>
      <div className="workspace"><div className="grid">{page?.pads.map((pad, i) => <button key={i} className={`pad ${selected === i ? "selected" : ""} ${pad ? "filled" : ""} ${mode === "running" && playback?.playing.some(voice => voice.page === pageIndex && voice.pad === i) ? "playing" : ""}`} onClick={() => mode === "prepare" ? editPad(i) : void playPad(pageIndex, i)} disabled={mode === "stopped" || (mode === "running" && !pad?.enabled)}><span>{mode === "running" && playback?.playing.some(voice => voice.page === pageIndex && voice.pad === i) ? "再生中" : pad?.kind === "bgm" ? "BGM" : pad ? "効果音" : "空き"}</span><strong>{pad?.name || "音源を追加"}</strong><small>{pad?.key || "キー未設定"}</small></button>)}</div>
      <aside><h2>{mode === "prepare" ? "パッド設定" : "再生操作"}</h2>{mode !== "prepare" ? <><p>パッドまたは割り当てたキーで再生します。Escで全停止します。</p><h3>再生中のBGM</h3>{playback?.playing.filter(voice => voice.bgm).map(voice => <p key={`${voice.page}-${voice.pad}`}><strong>{voice.name}</strong><br />{voice.looping ? "ループ · " : "残り "}{Math.ceil(voice.remainingSeconds)} 秒</p>)}{!playback?.playing.some(voice => voice.bgm) && <p>再生なし</p>}</> : <>{selected === null ? <p>パッドを選択してください。</p> : <><p>位置 {selected + 1}</p><button disabled={busy} onClick={importPad}>{draft ? "音源を差し替え" : "音源を取り込む"}</button>{draft && <div className="form">
        <label>名前<input value={draft.name} onChange={e => setDraft({ ...draft, name: e.target.value })} /></label>
        <label>種別<select value={draft.kind} onChange={e => setDraft({ ...draft, kind: e.target.value as Pad["kind"] })}><option value="effect">効果音</option><option value="bgm">BGM</option></select></label>
        <label>キー<input value={draft.key ?? ""} maxLength={1} onChange={e => setDraft({ ...draft, key: e.target.value || null })} /></label>
        <label>音量 {Math.round(draft.gain * 100)}%<input type="range" min="0" max="1" step="0.01" value={draft.gain} onChange={e => setDraft({ ...draft, gain: Number(e.target.value) })} /></label>
        <label>開始位置（秒）<input type="number" min="0" step="0.1" value={draft.startSeconds} onChange={e => setDraft({ ...draft, startSeconds: Number(e.target.value) })} /></label>
        <label>終了位置（秒、空欄は最後まで）<input type="number" min="0" step="0.1" value={draft.endSeconds ?? ""} onChange={e => setDraft({ ...draft, endSeconds: e.target.value === "" ? null : Number(e.target.value) })} /></label>
        <label>フェード（ミリ秒）<input type="number" min="0" value={draft.fadeMs} onChange={e => setDraft({ ...draft, fadeMs: Number(e.target.value) })} /></label>
        <label className="check"><input type="checkbox" checked={draft.looping} onChange={e => setDraft({ ...draft, looping: e.target.checked })} />ループ</label>
        <label className="check"><input type="checkbox" checked={draft.enabled} onChange={e => setDraft({ ...draft, enabled: e.target.checked })} />有効</label>
        <div className="actions"><button className="primary" disabled={busy} onClick={() => savePad()}>保存</button><button disabled={busy} onClick={() => savePad(true)}>パッドを消去</button></div>
      </div>}</>}</>}</aside></div></>}
  </main>;
}
export default App;
