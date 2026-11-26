import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import "./App.css";

type Pad = { name: string; asset: string; kind: "bgm" | "effect"; key: string | null; gain: number; startSeconds: number; endSeconds: number | null; looping: boolean; fadeMs: number; enabled: boolean };
type OutputDevice = { backend: string; id: string; name: string; configurations: { channels: number; minSampleRate: number; maxSampleRate: number; sampleFormat: string }[] };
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
  const page = project?.pages[pageIndex];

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
    <header><div><h1>Audio Clip DJ</h1><span className="status">準備モード</span></div><div className="actions"><button disabled={busy} onClick={refreshOutputs}>出力機器</button><button disabled={busy} onClick={() => chooseProject(true)}>新規作成</button><button disabled={busy} onClick={() => chooseProject(false)}>開く</button></div></header>
    <div className="notice">音声出力と本番操作は開発中です。パッドの登録と設定を保存できます。</div>
    {showOutputs && <section className="output-settings"><h2>出力機器</h2><p>このコンピュータで使う機器を選択します。出力の再生機能は開発中です。</p><label>出力先<select value={outputId} onChange={e => { setOutputId(e.target.value); localStorage.setItem("outputDeviceId", e.target.value); }}><option value="">選択してください</option>{outputId && !outputs.some(device => device.id === outputId) && <option value={outputId}>保存した機器が見つかりません</option>}{outputs.map(device => <option key={device.id} value={device.id}>{device.backend} / {device.name}</option>)}</select></label>{outputs.filter(device => device.id === outputId).map(device => <p key={device.id}>対応形式 {device.configurations.map(config => `${config.channels}ch ${config.minSampleRate}–${config.maxSampleRate} Hz ${config.sampleFormat}`).join(" / ") || "取得できません"}</p>)}<button disabled={busy || !outputs.some(device => device.id === outputId)} onClick={() => run(async () => { await invoke("start_output_test", { deviceId: outputId }); setMessage("選択した機器の最初の2チャンネルでテスト音を1秒間再生します。"); })}>テスト音を再生</button> <button onClick={() => invoke("stop_output_test")}>テスト音を停止</button> <button disabled={busy} onClick={refreshOutputs}>再検出</button> <button onClick={() => setShowOutputs(false)}>閉じる</button></section>}
    {message && <div className="message" role="status">{message}</div>}
    {!project ? <section className="empty"><h2>プロジェクトを開く</h2><p>公演ごとにフォルダを作成し、音源とパッドの設定を保存します。</p><button onClick={() => chooseProject(true)} disabled={busy}>新規プロジェクト</button></section> : <>
      <div className="toolbar"><div><strong>{project.name}</strong><small>{directory}</small></div><div className="tabs">{project.pages.map((p, i) => <button className={i === pageIndex ? "active" : ""} key={i} onClick={() => { setPageIndex(i); setSelected(null); setDraft(null); }}>{p.name}</button>)}<button disabled={busy} onClick={addPage}>＋ ページ</button></div></div>
      <div className="workspace"><div className="grid">{page?.pads.map((pad, i) => <button key={i} className={`pad ${selected === i ? "selected" : ""} ${pad ? "filled" : ""}`} onClick={() => editPad(i)}><span>{pad?.kind === "bgm" ? "BGM" : pad ? "効果音" : "空き"}</span><strong>{pad?.name || "音源を追加"}</strong><small>{pad?.key || "キー未設定"}</small></button>)}</div>
      <aside><h2>パッド設定</h2>{selected === null ? <p>パッドを選択してください。</p> : <><p>位置 {selected + 1}</p><button disabled={busy} onClick={importPad}>{draft ? "音源を差し替え" : "音源を取り込む"}</button>{draft && <div className="form">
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
      </div>}</>}</aside></div></>}
  </main>;
}
export default App;
