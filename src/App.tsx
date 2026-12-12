import { ClipLevelMeter, MixerFader } from "./MixerControls";
import { CueEditor, type CueEdit } from "./CueEditor";
import { ClipMixer, MixerStrip, PadEditor } from "./ClipMixer";
import { createPortal } from "react-dom";
import { useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Channel, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { Waveform } from "./Waveform";
import type { Pad, OutputDevice, PlaybackStatus, Project, MonitorStatus } from "./types";
import "./App.css";

function App() {
  const [settingsRoot, setSettingsRoot] = useState<HTMLElement | null>(null);
  const popup = useRef<Window | null>(null);
  const [rehearseFirst, setRehearseFirst] = useState(true);
  const [editingNotes, setEditingNotes] = useState(false);
  const [rowLayout, setRowLayout] = useState(() => localStorage.getItem("cue-layout") === "row");
  const [adjusting, setAdjusting] = useState<{ page: number; pad: number } | null>(null);
  const [inlineCueDraft, setInlineCueDraft] = useState<Pad | null>(null);
  const [cueEdits, setCueEdits] = useState<Record<string, CueEdit>>({});
  const [cueEditError, setCueEditError] = useState("");
  const [adjustmentPending, setAdjustmentPending] = useState(false);
  const [notes, setNotes] = useState("");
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
  const [preparationErrors, setPreparationErrors] = useState<PlaybackStatus["errors"]>([]);
  const [stopReason, setStopReason] = useState("");
  const [nameDialog, setNameDialog] = useState<({ kind: "project"; folder: string } | { kind: "page" } | { kind: "renamePage"; page: number }) & { value: string } | null>(null);
  const [outputs, setOutputs] = useState<OutputDevice[]>([]);
  const [outputId, setOutputId] = useState(() => localStorage.getItem("outputDeviceId") || "");
  const [showOutputs, setShowOutputs] = useState(false);
  const [firstChannel, setFirstChannel] = useState(() => Number(localStorage.getItem(`outputChannel:${localStorage.getItem("outputDeviceId") || ""}`) || "0"));
  const output = outputs.find(device => device.id === outputId);
  const [outputBackendChoice, setOutputBackendChoice] = useState<string | null>(null);
  const outputBackends = [...new Set(outputs.map(device => device.backend))];
  const outputBackend = output?.backend ?? (outputBackendChoice && outputBackends.includes(outputBackendChoice) ? outputBackendChoice : undefined)
    ?? outputBackends.find(backend => backend.toLowerCase() === "wasapi")
    ?? outputBackends[0] ?? "";
  const devicesForBackend = outputs.filter(device => device.backend === outputBackend);
  const channelCount = Math.max(0, ...(output?.configurations.map(config => config.channels) || []));
  const [monitorDeviceId, setMonitorDeviceId] = useState(() => localStorage.getItem("monitorDeviceId") || "");
  const [monitorFirstChannel, setMonitorFirstChannel] = useState(() => Number(localStorage.getItem(`monitorChannel:${localStorage.getItem("monitorDeviceId") || ""}`) || "0"));
  const [monitorGain, setMonitorGain] = useState(() => Number(localStorage.getItem("monitorGain") ?? "0.5"));
  const [monitorAppliedRate, setMonitorAppliedRate] = useState<number | null>(null);
  const [monitorStatus, setMonitorStatus] = useState<MonitorStatus | null>(null);
  const [previewCue, setPreviewCue] = useState<{ key: string; start: number } | null>(null);
  const [retainOnStop, setRetainOnStop] = useState<Record<string, boolean>>({});
  const monitorOutput = outputs.find(device => device.id === monitorDeviceId);
  const monitorChannelCount = Math.max(0, ...(monitorOutput?.configurations.map(config => config.channels) || []));
  const [playback, setPlayback] = useState<PlaybackStatus | null>(null);
  const [appliedRate, setAppliedRate] = useState<number | null>(null);
  const [padErrors, setPadErrors] = useState<Record<string, string>>({});
  const [master, setMaster] = useState(1);
  const [bgmGain, setBgmGain] = useState(1);
  const [effectGain, setEffectGain] = useState(1);
  const [mode, setMode] = useState<"prepare" | "rehearsal" | "live" | "stopped">("prepare");
  const currentMode = useRef(mode);
  currentMode.current = mode;
  const previousMode = useRef<"rehearsal" | "live">("rehearsal");
  const [preparationStopped, setPreparationStopped] = useState(false);
  const testHold = useRef<{ held: boolean; pending: boolean } | null>(null);
  const [recoveryPending, setRecoveryPending] = useState(false);
  const generation = useRef<number | null>(null);
  const stopCount = useRef(0);
  const monitorEpoch = useRef(0);
  const liveAuditionPending = useRef(false);
  const auditionEpoch = useRef(0);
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
  function clearPreparationError(page: number, pad: number) {
    setPreparationErrors(current => current.filter(error => error.page !== page || error.pad !== pad));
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
        if (!currentDraft.enabled) clearPreparationError(context.page, context.selected);
      }
      setSaveState("saved");
    })();
    saveTask.current = task;
    void task.finally(() => { if (saveTask.current === task) saveTask.current = null; }).catch(() => {});
    return task;
  }
  useEffect(() => {
    if (busy || saveState !== "pending") return;
    const timer = window.setTimeout(() => { void flushDraft().catch(error => setMessage(`自動保存できません: ${String(error)}`)); }, 600);
    return () => window.clearTimeout(timer);
  }, [busy, draft, saveState]);

  function reflectStop(reason = "操作者による全停止") {
    auditionEpoch.current += 1;
    endOutputTest();
    stopCount.current += 1;
    setStopReason(reason);
    generation.current = null;
    if (currentMode.current === "prepare") setPreparationStopped(true);
    setMode(current => current === "prepare" ? current : "stopped");
    setMonitorActive(false);
    setPreviewCue(null);
    setPadErrors({});
    setPlayback(null);
  }
  async function stopAll() {
    reflectStop();
    await invoke("stop_all").catch(error => setMessage(String(error)));
  }
  useEffect(() => {
    let active = true;
    const subscription = listen("native-emergency-stop", () => { if (active) reflectStop(); });
    void subscription.catch(error => { if (active) setMessage(String(error)); });
    return () => {
      active = false;
      void subscription.then(unlisten => unlisten()).catch(() => {});
    };
  }, []);
  useEffect(() => {
    setCueEdits({});
    setRetainOnStop({});
  }, [directory]);

  useEffect(() => setEditingNotes(false), [directory, pageIndex]);

  function openPreferences() {
    if (popup.current && !popup.current.closed) {
      popup.current.focus();
      return;
    }
    const child = window.open("about:blank", "audio-clip-settings", "popup,width=1080,height=740");
    if (!child) { setMessage("設定ウィンドウを開けませんでした。"); return; }
    popup.current = child;
    child.document.title = "Audio Clip DJ — 環境設定";
    document.querySelectorAll('style, link[rel="stylesheet"]').forEach(node => {
      child.document.head.append(node.cloneNode(true));
    });
    const root = child.document.createElement("main");
    root.className = "settings-window";
    child.document.body.append(root);
    child.addEventListener("pagehide", () => {
      endOutputTest();
      setSettingsRoot(null);
    }, { once: true });
    setSettingsRoot(root);
  }

  async function closePreferences() {
    endOutputTest();
    try {
      await invoke("close_preferences");
      popup.current = null;
      setSettingsRoot(null);
      setShowOutputs(false);
    } catch (error) {
      setMessage(String(error));
    }
  }

  useEffect(() => () => { if (popup.current) void invoke("close_preferences").catch(() => {}); }, []);
  useEffect(() => {
    if (mode !== "prepare" && popup.current) void closePreferences();
    setAdjusting(null);
    setInlineCueDraft(null);
  }, [mode]);

  async function stopPad(page: number, pad: number) {
    const token = generation.current;
    if (token !== null) {
      await invoke("stop_pad", { page, pad, generation: token }).catch(error => setMessage(String(error)));
    }
  }

  async function playPad(pageNumber: number, padNumber: number) {
    const token = generation.current;
    if (token === null) return;
    const key = `${pageNumber}-${padNumber}`;
    try {
      await invoke("play_pad", { page: pageNumber, pad: padNumber, generation: token });
    } catch (error) {
      if (generation.current !== token) return;
      setPadErrors(current => ({ ...current, [key]: String(error) }));
      const pad = projectRef.current?.pages[pageNumber]?.pads[padNumber];
      setMessage(pad ? `「${pad.name}」を再生できません: ${String(error)}` : String(error));
    }
  }
  async function resumeAudio(
    command: "resume_performance" | "resume_preparation",
    expectedStopCount: number,
    options: { monitorGeneration?: number; requireLiveReadiness?: boolean } = {},
  ): Promise<number | null> {
    const monitorGeneration = options.monitorGeneration ?? await invoke<number>("monitor_generation");
    if (stopCount.current !== expectedStopCount) return null;
    const token = await invoke<number | null>(command, { monitorGeneration, requireLiveReadiness: options.requireLiveReadiness ?? false });
    if (stopCount.current !== expectedStopCount) { await invoke("stop_all"); return null; }
    return token ?? 0;
  }
  async function resumePreparation() {
    await run(async () => {
      const count = stopCount.current;
      if (await resumeAudio("resume_preparation", count) === null) return;
      setPreparationStopped(false); setStopReason("");
    });
  }
  async function startPerformance() {
    if (!outputId) {
      await openOutputSettings("会場用の機器と端子を選択してください。");
      return;
    }
    const targetMode = recoveryPending ? previousMode.current : rehearseFirst ? "rehearsal" : "live";
    await run(async () => {
      const initialStopCount = stopCount.current;
      const monitorGeneration = await invoke<number>("monitor_generation");
      if (stopCount.current !== initialStopCount) return;
      await flushDraft();
      if (stopCount.current !== initialStopCount) return;
      const devices = await invoke<OutputDevice[]>("list_outputs");
      if (stopCount.current !== initialStopCount) return;
      if (!updateOutputs(devices)) {
        openPreferences();
        setShowOutputs(true);
        throw new Error("保存した会場用の機器または端子が見つかりません。出力設定を確認してください。");
      }
      setShowOutputs(false);
      setMessage("会場出力と音源を準備しています…");
      setPreparationErrors([]);
      const progress = new Channel<
        { kind: "progress"; message: string } | { kind: "error"; error: PlaybackStatus["errors"][number] }
      >();
      progress.onmessage = update => {
        if (stopCount.current !== initialStopCount) return;
        if (update.kind === "progress") setMessage(update.message);
        else setPreparationErrors(current => [...current, update.error]);
      };
      const rate = await invoke<number>("prepare_performance", {
        directory, deviceId: outputId, firstChannel, monitorGeneration, progress,
      }).finally(() => { progress.onmessage = () => {}; });
      setAppliedRate(rate);
      if (stopCount.current !== initialStopCount) { await invoke("close_performance"); return; }
      let token: number | null;
      try {
        await invoke("set_master", { gain: master });
        await invoke("set_group_gain", { bgm: true, gain: bgmGain });
        await invoke("set_group_gain", { bgm: false, gain: effectGain });
        token = await resumeAudio("resume_performance", initialStopCount, {
          monitorGeneration, requireLiveReadiness: targetMode === "live",
        });
      } catch (error) {
        await invoke("close_performance");
        throw error;
      }
      if (token === null) { await invoke("close_performance"); return; }
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); await invoke("close_performance"); return; }
      generation.current = token;
      setCueEdits({});
      previousMode.current = targetMode;
      setPreparationStopped(false);
      setRecoveryPending(false);
      setStopReason("");
      setMessage("");
      setMode(targetMode);
    });
  }
  async function resumePerformance() {
    await run(async () => {
      const initialStopCount = stopCount.current;
      const token = await resumeAudio("resume_performance", initialStopCount, { requireLiveReadiness: previousMode.current === "live" });
      if (token === null) return;
      if (stopCount.current !== initialStopCount) { await invoke("stop_all"); return; }
      generation.current = token; setStopReason(""); setMode(previousMode.current);
    });
  }
  async function enterLive() {
    await run(async () => {
      const initialStopCount = stopCount.current;
      await invoke("check_live_readiness");
      if (stopCount.current !== initialStopCount) return;
      const expectedStopCount = initialStopCount + 1;
      reflectStop();
      const monitorGeneration = await invoke<number>("stop_all");
      if (stopCount.current !== expectedStopCount) return;
      const token = await resumeAudio("resume_performance", expectedStopCount, { monitorGeneration, requireLiveReadiness: true });
      if (token === null) return;
      if (stopCount.current !== expectedStopCount) { await invoke("stop_all"); return; }
      generation.current = token;
      previousMode.current = "live";
      setStopReason("");
      setRehearseFirst(false);
      setMode("live");
    });
  }
  async function leavePerformance() {
    await run(async () => {
      monitorEpoch.current += 1;
      const expectedStopCount = stopCount.current + 1;
      reflectStop(recoveryPending ? stopReason : undefined);
      const monitorGeneration = await invoke<number>("stop_all");
      await invoke("close_performance");
      setAppliedRate(null);
      setPreparationStopped(true);
      setMode("prepare");
      if (recoveryPending) {
        setShowOutputs(true);
        setMessage("会場用の機器と端子を確認し、「復帰」を押してください。テスト音は任意です。");
        updateOutputs(await invoke<OutputDevice[]>("list_outputs"));
      } else if (await resumeAudio("resume_preparation", expectedStopCount, { monitorGeneration }) !== null) {
        setPreparationStopped(false);
        setStopReason("");
      }
    });
  }
  const padShortcuts = useMemo(() => {
    const shortcuts = new Map<string, { page: number; pad: number }>();
    project?.pages.forEach((page, pageIndex) => page.pads.forEach((pad, padIndex) => {
      const key = pad?.key?.trim().toLowerCase();
      if (pad?.enabled && key) shortcuts.set(key, { page: pageIndex, pad: padIndex });
    }));
    return shortcuts;
  }, [project]);

  useEffect(() => {
    function handleKey(event: KeyboardEvent) {
      if (event.key === "Escape") { event.preventDefault(); if (!event.repeat) void stopAll(); return; }
      if ((adjusting && !inlineCueDraft) || (mode !== "rehearsal" && mode !== "live") || event.repeat || event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return;
      const target = event.target;
      if (target instanceof HTMLElement
          && (target.isContentEditable || target.closest("textarea, select, input:not([type=range])"))) return;
      // Keep native slider navigation available while the slider has focus.
      if (target instanceof HTMLInputElement && target.type === "range"
          && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "PageUp", "PageDown"].includes(event.key)) return;
      const cue = padShortcuts.get(event.key.toLowerCase());
      if (!cue) return;
      event.preventDefault();
      if (!event.shiftKey) void playPad(cue.page, cue.pad);
    }
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [mode, padShortcuts, adjusting, inlineCueDraft]);
  const performanceOpen = mode !== "prepare";
  useEffect(() => {
    if (!performanceOpen) { setPlayback(null); return; }
    let active = true;
    let timer: number | undefined;
    const epoch = monitorEpoch.current;
    const isCurrent = () => active && epoch === monitorEpoch.current;

    async function poll() {
      const stops = stopCount.current;
      try {
        const status = await invoke<PlaybackStatus>("performance_status");
        if (!isCurrent() || stops !== stopCount.current) return;
        const armed = generation.current !== null;
        setPlayback(armed ? status : { ...status, peak: 0, playing: [] });
        if (armed && (status.playing.length || status.errors.length)) {
          setPadErrors(current => {
            if (!status.errors.length && !Object.keys(current).length) return current;
            const next = { ...current };
            for (const voice of status.playing) delete next[`${voice.page}-${voice.pad}`];
            for (const error of status.errors) next[`${error.page}-${error.pad}`] = error.reason;
            return next;
          });
        }
        if (armed && status.errors.length) {
          const error = status.errors[status.errors.length - 1];
          setMessage(`「${error.name}」を再生できません: ${error.reason}`);
        }
        if (status.failed) {
          generation.current = null;
          setRecoveryPending(true);
          setMode("stopped");
          setStopReason(status.failureReason ?? "会場出力の異常");
          setMessage(`${status.failureReason ?? "会場出力に異常があります"}。「復帰の出力設定を開く」から出力先を確認してください。`);
        }
      } catch (error) {
        if (isCurrent() && stops === stopCount.current) setMessage(String(error));
      } finally {
        if (isCurrent()) timer = window.setTimeout(poll, rowLayout ? 100 : 150);
      }
    }

    void poll();
    return () => { active = false; window.clearTimeout(timer); };
  }, [performanceOpen, rowLayout]);

  async function run(action: () => Promise<void>) {
    setBusy(true); setMessage("");
    try { await action(); } catch (error) { setMessage(String(error)); } finally { setBusy(false); }
  }

  function selectVenueDevice(id: string) {
    endOutputTest();
    setAppliedRate(null);
    setOutputId(id);
    localStorage.setItem("outputDeviceId", id);
    setFirstChannel(Number(localStorage.getItem(`outputChannel:${id}`) || "0"));
  }

  function updateOutputs(devices: OutputDevice[]) {
    setOutputs(devices);
    const device = devices.find(item => item.id === outputId);
    const routeAvailable = firstChannel >= 0 && firstChannel % 2 === 0
      && device?.configurations.some(config => config.channels >= firstChannel + 2);
    if (!routeAvailable) {
      endOutputTest();
    }
    return routeAvailable;
  }

  async function openOutputSettings(instruction?: string) {
    await run(async () => {
      openPreferences();
      setShowOutputs(true);
      const devices = await invoke<OutputDevice[]>("list_outputs");
      updateOutputs(devices);
      if (instruction) setMessage(instruction);
    });
  }

  function refreshOutputs() {
    return openOutputSettings();
  }

  const monitorConflict = useMemo(() => {
    if (!monitorDeviceId) return false;
    if (monitorFirstChannel % 2 !== 0) return true;
    if (outputId && outputId.replace(/^exclusive:/, "") === monitorDeviceId && firstChannel === monitorFirstChannel) return true;
    return false;
  }, [monitorDeviceId, monitorFirstChannel, outputId, firstChannel]);

  function endOutputTest() {
    const hold = testHold.current;
    if (!hold) return;
    hold.held = false;
    void invoke("stop_output_test").catch(error => setMessage(String(error)));
    if (!hold.pending) testHold.current = null;
  }

  useEffect(() => {
    const release = () => endOutputTest();
    const visibility = () => { if (document.hidden) release(); };
    window.addEventListener("blur", release);
    document.addEventListener("visibilitychange", visibility);
    return () => { release(); window.removeEventListener("blur", release); document.removeEventListener("visibilitychange", visibility); };
  }, []);

  async function beginOutputTest(monitor: boolean) {
    if (testHold.current) return;
    const deviceId = monitor ? monitorDeviceId : outputId;
    const channel = monitor ? monitorFirstChannel : firstChannel;
    if (!deviceId || (monitor && monitorConflict)) return;
    const hold = { held: true, pending: true };
    testHold.current = hold;
    setMessage("");
    try {
      const token = await invoke<number>("start_output_test", { deviceId, firstChannel: channel, venueDeviceId: monitor ? outputId || null : null, venueFirstChannel: monitor ? firstChannel : null });
      if (!hold.held) { await invoke("stop_output_test"); return; }
      await invoke("activate_output_test", { token });
      if (hold.held) {
        const name = outputs.find(device => device.id === deviceId)?.name;
        const target = name ? `${name} / 出力` : monitor ? "試聴出力" : "会場出力";
        setMessage(`${target} ${channel + 1}–${channel + 2} のテスト音を再生中です。`);
      }
    } catch (error) {
      if (hold.held) setMessage(String(error));
    } finally {
      hold.pending = false;
      if (!hold.held && testHold.current === hold) testHold.current = null;
    }
  }

  function testButton(monitor: boolean) {
    return {
      onPointerDown: (event: React.PointerEvent<HTMLButtonElement>) => {
        if (event.button !== 0) return;
        event.preventDefault(); event.currentTarget.setPointerCapture(event.pointerId);
        void beginOutputTest(monitor);
      },
      onPointerUp: endOutputTest,
      onPointerCancel: endOutputTest,
      onLostPointerCapture: endOutputTest,
      onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>) => {
        if ((event.key === " " || event.key === "Enter") && !event.repeat) { event.preventDefault(); void beginOutputTest(monitor); }
      },
      onKeyUp: (event: React.KeyboardEvent<HTMLButtonElement>) => {
        if (event.key === " " || event.key === "Enter") { event.preventDefault(); endOutputTest(); }
      },
      onBlur: endOutputTest,
      onContextMenu: (event: React.MouseEvent<HTMLButtonElement>) => event.preventDefault(),
    };
  }

  async function audition(pad: Pad | null | undefined, fromDraft: boolean, key?: string) {
    if (!pad?.asset || !directory) { setMessage("試聴する音源がありません。"); return; }
    if (!monitorDeviceId) {
      setMessage(fromDraft ? "試聴用機器を選択してください。" : "試聴には出力設定で試聴用機器を選んでください。");
      return;
    }
    if (monitorConflict) { setMessage("試聴用チャンネルは会場用と重なっています。"); return; }
    const epoch = auditionEpoch.current;
    const start = async () => {
      const token = await invoke<number>("monitor_generation");
      if (epoch !== auditionEpoch.current) return;
      if (fromDraft) await flushDraft();
      if (epoch !== auditionEpoch.current) return;
      const rate = await invoke<number>("start_audition", {
        directory,
        asset: pad.asset,
        startSeconds: pad.startSeconds,
        endSeconds: pad.endSeconds,
        fadeInMs: pad.fadeInMs ?? (pad.kind === "bgm" ? pad.fadeMs : 0),
        fadeOutMs: pad.kind === "bgm" && pad.looping ? 0 : pad.fadeOutMs ?? 0,
        deviceId: monitorDeviceId,
        firstChannel: monitorFirstChannel,
        gain: monitorGain,
        generation: token,
        venueDeviceId: outputId || null,
        venueFirstChannel: firstChannel,
      });
      if (epoch !== auditionEpoch.current) return;
      setMonitorAppliedRate(rate);
      setPreviewCue(key === undefined ? null : { key, start: pad.startSeconds });
      setMonitorStatus(null);
      setMonitorActive(true);
      setMessage(fromDraft
        ? `「${pad.name}」を開始位置から試聴しています（適用 ${rate} Hz）。`
        : `「${pad.name}」を試聴出力で再生しています（適用 ${rate} Hz）。`);
    };
    if (fromDraft) {
      await run(start);
      return;
    }
    if (generation.current === null || liveAuditionPending.current) return;
    liveAuditionPending.current = true;
    try {
      await start();
    } catch (error) {
      if (epoch === auditionEpoch.current) setMessage(String(error));
    } finally {
      liveAuditionPending.current = false;
    }
  }


  async function stopMonitor() {
    auditionEpoch.current += 1;
    setMonitorActive(false);
    setPreviewCue(null);
    await invoke("stop_monitor").catch(error => setMessage(String(error)));
  }

  async function auditionPad(pageNumber: number, padNumber: number) {
    const pad = projectRef.current?.pages[pageNumber]?.pads[padNumber];
    const edit = cueEdits[`${pageNumber}-${padNumber}`];
    await audition(pad && edit ? { ...pad, ...edit } : pad, false, `${pageNumber}-${padNumber}`);
  }

  const [monitorActive, setMonitorActive] = useState(false);
  async function setPreviewPaused(paused: boolean) {
    if (!monitorStatus?.playing) return;
    const { token } = monitorStatus;
    try {
      await invoke("set_monitor_paused", { token, paused });
      setMonitorStatus(current => current?.token === token ? { ...current, paused } : current);
    } catch (error) { setMessage(String(error)); }
  }

  async function pausePad(page: number, pad: number) {
    const token = generation.current;
    if (token !== null) await invoke("pause_pad", { page, pad, generation: token }).catch(error => setMessage(String(error)));
  }

  useEffect(() => {
    if (!monitorActive) { setMonitorStatus(null); return; }
    let active = true;
    let timer: number | undefined;
    async function poll() {
      try {
        const status = await invoke<MonitorStatus>("monitor_status");
        if (!active) return;
        setMonitorStatus(status);
        if (status.failed || !status.playing) {
          setMonitorActive(false);
          setPreviewCue(null);
          if (status.failed) setMessage("試聴出力または音源の先読みに異常が発生しました。会場出力は継続中です。");
        }
      } catch {
        // A later poll can recover from a transient IPC failure.
      } finally {
        if (active) timer = window.setTimeout(poll, 100);
      }
    }
    timer = window.setTimeout(poll, 100);
    return () => { active = false; window.clearTimeout(timer); };
  }, [monitorActive, previewCue]);

  async function chooseProject(create: boolean) {
    await run(async () => {
      await flushDraft();
      const folder = await open({ directory: true, multiple: false, title: create ? "新規プロジェクトの保存先" : "プロジェクトを開く" });
      if (!folder) return;
      if (create) { setNameDialog({ kind: "project", folder, value: "新しい公演" }); return; }
      const { project: next, missingAssets } = await invoke<{ project: Project; missingAssets: PlaybackStatus["errors"] }>(
        "open_project", { directory: folder },
      );
      setPreparationErrors(missingAssets);
      projectRef.current = next; setDirectory(folder); setProject(next); setPageIndex(0); setSelected(null); selectDraft(null);
      if (folder !== directory) setRecoveryPending(false);
    });
  }

  async function persist(next: Project) {
    await invoke("save_project", { directory, project: next });
    projectRef.current = next;
    setProject(next);
  }

  async function editPad(index: number, targetPage = pageIndex) {
    try {
      await flushDraft();
      const pad = projectRef.current?.pages[targetPage]?.pads[index];
      setPageIndex(targetPage);
      contextRef.current = { directory, page: targetPage, selected: index };
      setSelected(index);
      selectDraft(pad ? { ...pad } : null);
    }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }
  useEffect(() => {
    if (mode !== "prepare" || selected !== null || busy || !page) return;
    void editPad(Math.max(0, page.pads.findIndex(Boolean)));
  }, [mode, selected, busy, page]);

  async function selectPage(index: number) {
    if (index === pageIndex || adjustmentPending) return;
    try {
      await flushDraft();
      setAdjusting(null);
      setInlineCueDraft(null);
      setPageIndex(index);
      const nextPage = projectRef.current?.pages[index];
      setNotes(nextPage?.notes ?? "");
      if (mode === "prepare") {
        const first = Math.max(0, nextPage?.pads.findIndex(Boolean) ?? 0);
        setSelected(first);
        selectDraft(nextPage?.pads[first] ?? null);
      } else {
        setSelected(null);
        selectDraft(null);
      }
    }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }

  const reusableAssets = useMemo(() => {
    const assets = new Map<string, string>();
    for (const projectPage of project?.pages ?? []) {
      for (const pad of projectPage.pads) {
        if (pad && !assets.has(pad.asset)) assets.set(pad.asset, `${projectPage.name} / ${pad.name}`);
      }
    }
    return assets;
  }, [project]);

  async function useExistingAssetAt(index: number, asset: string) {
    if (selected !== index) {
      await editPad(index);
      if (contextRef.current.selected !== index) return;
    }
    useExistingAsset(asset);
  }

  function useExistingAsset(asset: string) {
    const label = reusableAssets.get(asset);
    if (!label || contextRef.current.selected === null) return;
    const draft = draftRef.current;
    changeDraft(draft
      ? { ...draft, asset, startSeconds: 0, endSeconds: null }
      : { name: label, asset, kind: "effect", color: "neutral", key: null, gain: 1, startSeconds: 0, endSeconds: null, looping: false, repeat: "ignore", fadeMs: 500, enabled: true });
  }

  async function importPad(dropped?: string, target = selected) {
    if (target === null || !project || !page) return;
    await run(async () => {
      await flushDraft();
      const source = dropped ?? await open({ multiple: false, filters: [{ name: "音声", extensions: ["wav", "mp3"] }] });
      if (!source) return;
      setMessage("音源をコピーし、再生できるか確認しています…");
      const asset = await invoke<string>("import_audio", { directory, source });
      const name = source.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "") || "音源";
      const next = structuredClone(projectRef.current!);
      const current = next.pages[pageIndex].pads[target];
      next.pages[pageIndex].pads[target] = current
        ? { ...current, asset, startSeconds: 0, endSeconds: null }
        : { name, asset, kind: "effect", color: "neutral", key: null, gain: 1, startSeconds: 0, endSeconds: null, looping: false, repeat: "ignore", fadeMs: 500, enabled: true };
      await persist(next);
      await editPad(target);
      clearPreparationError(pageIndex, target);
      setMessage("音源を取り込み、パッドを保存しました。");
    });
  }

  useEffect(() => {
    if (mode !== "prepare" || !project || busy) return;
    let active = true;
    const listener = listen<[string[], number, number]>("clip-file-drop", ({ payload: [paths, x, y] }) => {
      if (!active || paths.length !== 1) return;
      const scale = window.devicePixelRatio;
      const target = document.elementFromPoint(x / scale, y / scale)
        ?.closest<HTMLElement>("[data-drop-pad]");
      if (target && /\.(wav|mp3)$/i.test(paths[0])) void importPad(paths[0], Number(target.dataset.dropPad));
    });
    return () => { active = false; void listener.then(unlisten => unlisten()); };
  }, [project, pageIndex, mode, busy, directory, selected]);

  async function savePad(remove = false, target = selected) {
    if (!projectRef.current || target === null) return;
    await run(async () => {
      if (!remove) {
        await flushDraft();
        setMessage("保存しました");
        return;
      }

      // Finish any write already issued. Removing the pad does not require
      // committing the current draft, which may contain invalid settings.
      if (target !== selected) await flushDraft();
      else await saveTask.current?.catch(() => {});
      const current = projectRef.current;
      if (!current) return;
      const next = structuredClone(current);
      next.pages[pageIndex].pads[target] = null;
      await persist(next);
      clearPreparationError(pageIndex, target);
      if (target === selected) selectDraft(null);
      setMessage("パッドを消去しました");
    });
  }

  async function submitName() {
    if (!nameDialog?.value.trim()) return;
    const dialog = nameDialog;
    const name = dialog.value.trim();
    await run(async () => {
      if (dialog.kind === "project") {
        const folder = dialog.folder;
        const next = await invoke<Project>("create_project", { directory: folder, name });
        setPreparationErrors([]);
        projectRef.current = next; setDirectory(folder); setProject(next); setPageIndex(0); setSelected(null); selectDraft(null);
        if (folder !== directory) setRecoveryPending(false);
      } else {
        await flushDraft();
        const next = structuredClone(projectRef.current!);
        if (dialog.kind === "renamePage") {
          next.pages[dialog.page].name = name;
          await persist(next);
        } else {
          next.pages.push({ name, pads: Array(16).fill(null) });
          await persist(next);
          setPageIndex(next.pages.length - 1);
          setSelected(null);
          selectDraft(null);
        }
      }
      setNameDialog(null);
    });
  }
  async function addPage() {
    try { await flushDraft(); setNameDialog({ kind: "page", value: "新しいページ" }); }
    catch (error) { setMessage(`保存できません: ${String(error)}`); }
  }


  function clipEditor(index: number, mixer: boolean) {
    const live = mode !== "prepare";
    const key = `${pageIndex}-${index}`;
    const unlocked = live && adjusting?.page === pageIndex && adjusting.pad === index && inlineCueDraft !== null;
    const original = page?.pads[index];
    const voice = mixer ? playback?.playing.find(item => item.page === pageIndex && item.pad === index) : undefined;
    const preview = mixer && previewCue?.key === key && monitorStatus?.playing ? monitorStatus : null;
    const draft = live ? (unlocked ? inlineCueDraft : original && { ...original, ...cueEdits[key] })
      : selected === index ? draftRef.current : original;
    const locked = live && (!unlocked || adjustmentPending);
    const update = (next: Pad) => {
      if (!draft) return;
      if (live) {
        if (!locked) setInlineCueDraft(next);
        return;
      }
      const change = Object.fromEntries(Object.entries(next).filter(([key, value]) => value !== draft[key as keyof Pad]));
      if (contextRef.current.selected === index && draftRef.current) {
        changeDraft({ ...draftRef.current, ...change });
        return;
      }
      const switchClip = () => {
        const pad = projectRef.current?.pages[pageIndex]?.pads[index];
        if (!pad) return;
        contextRef.current = { directory, page: pageIndex, selected: index };
        setSelected(index);
        selectDraft(null);
        changeDraft({ ...pad, ...change });
      };
      if (savedRevision.current === revision.current) switchClip();
      else void run(async () => {
        await flushDraft();
        switchClip();
      });
    };
    return <>{!mixer && <><h2>クリップ設定</h2><div className="clip-identification"><strong>{draft?.name ?? "空き"}</strong><span>位置 {index + 1}</span></div></>}<button disabled={busy || live} onClick={() => void importPad(undefined, index)}>{draft ? "音源を差し替え" : "音源を取り込む"}</button>{(mixer || reusableAssets.size > 0) && <label>既存の音源
        <select value="" disabled={busy || live || ![...reusableAssets.keys()].some(asset => asset !== draft?.asset)} onChange={event => void useExistingAssetAt(index, event.target.value)}>
          <option value="">音源を選択</option>
          {[...reusableAssets].filter(([asset]) => asset !== draft?.asset).map(([asset, label]) => <option key={asset} value={asset}>{label}</option>)}
        </select>
      </label>}{draft && <div className="form"><fieldset disabled={busy || locked} className="clip-fields">
        <label>名前<input disabled={live} value={draft.name} onChange={e => update({ ...draft, name: e.target.value })} /></label>
        <label>種別<select disabled={live} value={draft.kind} onChange={e => update({ ...draft, kind: e.target.value as Pad["kind"] })}><option value="effect">効果音</option><option value="bgm">BGM</option></select></label>
        <label>色<select disabled={live} value={draft.color ?? "neutral"} onChange={e => update({ ...draft, color: e.target.value as Pad["color"] })}><option value="neutral">標準</option><option value="blue">青</option><option value="green">緑</option><option value="amber">黄</option><option value="red">赤</option><option value="purple">紫</option></select></label>
        {draft.kind === "effect" ? <label>再押下<select value={draft.repeat ?? "ignore"} onChange={e => update({ ...draft, repeat: e.target.value as Pad["repeat"] })}><option value="ignore">無視</option><option value="restart">最初から</option></select></label>
          : <label>ループ<select value={String(draft.looping)} onChange={e => update({ ...draft, looping: e.target.value === "true" })}><option value="false">オフ</option><option value="true">オン</option></select></label>}
        <label>キー<input disabled={live} value={draft.key ?? ""} maxLength={1} onChange={e => update({ ...draft, key: e.target.value || null })} /></label>
        {!mixer && <label>音量 {Math.round(draft.gain * 100)}%<input type="range" min="0" max="1" step="0.01" value={draft.gain} onChange={e => update({ ...draft, gain: Number(e.target.value) })} /></label>}
        <Waveform
          key={`${directory}:${draft.asset}`}
          directory={directory}
          pad={draft}
          disabled={busy || locked}
          mixer={mixer}
          playhead={voice?.positionSeconds}
          previewHead={preview && previewCue ? previewCue.start + preview.elapsedSeconds : undefined}
          onStart={startSeconds => update({ ...draft, startSeconds })}
        />
        </fieldset>
        <div className="audition">
          <button disabled={busy || (live ? !draft.enabled || mode === "stopped" : preparationStopped) || !monitorDeviceId || monitorConflict || (preview !== null && !preview.paused)}
            onClick={() => preview?.paused ? void setPreviewPaused(false) : void audition(draft, !live, key)}>{preview?.paused ? "試聴再開" : "試聴"}</button>
          {mixer && <button disabled={!preview || preview.paused} onClick={() => void setPreviewPaused(true)}>一時停止</button>}
          {(mixer || monitorActive) && <button disabled={busy || (mixer ? !preview : !monitorActive)} onClick={() => {
            if (mixer && retainOnStop[key] && !preview?.paused) void setPreviewPaused(true);
            else void stopMonitor();
          }}>{preview?.paused ? "リセット" : "試聴停止"}</button>}
          {monitorConflict && !mixer && <small className="conflict">試聴用チャンネルが会場と重なっています</small>}
        </div>
        <fieldset disabled={busy || locked} className="clip-fields">
        <label>開始（秒）<input type="number" min="0" step="0.1" value={draft.startSeconds} onChange={e => update({ ...draft, startSeconds: Number(e.target.value) })} /></label>
        <label>終了（秒・任意）<input type="number" min="0" step="0.1" value={draft.endSeconds ?? ""} onChange={e => update({ ...draft, endSeconds: e.target.value === "" ? null : Number(e.target.value) })} /></label>
        {mixer ? <div className="mixer-fader-bank">
          <MixerFader label="音量" unit="%" max={100} step={1} value={Math.round(draft.gain * 100)}
            onChange={gain => update({ ...draft, gain: gain / 100 })} />
          <MixerFader label="フェードIN" unit="ms" max={5000} step={10} value={draft.fadeInMs ?? (draft.kind === "bgm" ? draft.fadeMs : 0)}
            onChange={fadeInMs => update({ ...draft, fadeInMs })} />
          <MixerFader label="フェードOUT" unit="ms" max={5000} step={10} value={draft.fadeOutMs ?? draft.fadeMs}
            onChange={fadeOutMs => update({ ...draft, fadeOutMs })} />
          <ClipLevelMeter peak={Math.max(voice?.paused ? 0 : voice?.peak ?? 0, preview?.paused ? 0 : preview?.peak ?? 0)} />
        </div> : <><label className="fade-field">フェードイン（ms）<input type="number" min="0" value={draft.fadeInMs ?? (draft.kind === "bgm" ? draft.fadeMs : 0)} onChange={event => update({ ...draft, fadeInMs: Number(event.target.value) })} /></label>
        <label className="fade-field">フェードアウト（ms）<input type="number" min="0" value={draft.fadeOutMs ?? draft.fadeMs} onChange={event => update({ ...draft, fadeOutMs: Number(event.target.value) })} /></label></>}
        <label className="check"><input type="checkbox" disabled={live} checked={draft.enabled} onChange={e => update({ ...draft, enabled: e.target.checked })} />有効</label>
        {live ? <>
          <p className="save-state" role="status" title={cueEditError || (unlocked ? "音量とフェードは再生中の音に適用します。再生範囲とループは次回から反映します。" : undefined)}>{unlocked ? (cueEditError || (adjustmentPending ? "音源を準備中…" : "クリップを編集中")) : "編集ロック中"}</p>
          <div className="actions">
            <button className="primary" disabled={!unlocked || adjustmentPending} onClick={() => void applyCueEdit(draft)}>適用してロック</button>
            <button disabled={!unlocked || adjustmentPending} onClick={() => { setAdjusting(null); setInlineCueDraft(null); }}>取消</button>
          </div>
        </> : <>
          {(mixer || selected === index) && <p className="save-state" role="status">{selected !== index || saveState === "saved" ? "保存済み" : saveState === "pending" ? "変更を保存待ち" : saveState === "saving" ? "保存中" : "保存に失敗しました"}</p>}
          <div className="actions">{(mixer || selected === index) && <button className="primary" disabled={busy || selected !== index} onClick={() => savePad()}>保存</button>}<button disabled={busy} onClick={() => savePad(true, index)}>音源を外す</button></div>
        </>}
      </fieldset></div>}</>;
  }

  async function swapClips(from: number, to: number) {
    if (mode !== "prepare" || busy || from === to || !page?.pads[from] || to < 0 || to >= page.pads.length) return;
    await run(async () => {
      await flushDraft();
      const current = projectRef.current;
      if (!current) return;
      const next = structuredClone(current);
      const pads = next.pages[pageIndex].pads;
      [pads[from], pads[to]] = [pads[to], pads[from]];
      await persist(next);
      setRetainOnStop(current => {
        const first = `${pageIndex}-${from}`;
        const second = `${pageIndex}-${to}`;
        return { ...current, [first]: !!current[second], [second]: !!current[first] };
      });
      await editPad(to);
    });
  }

  const firstEmpty = page?.pads.findIndex(pad => !pad);
  function renderClips(mixer: boolean) {
    return page?.pads.map((pad, i) => {
        const active = mode === "rehearsal" || mode === "live";
        const key = `${pageIndex}-${i}`;
        const playing = playback?.playing.find(voice => voice.page === pageIndex && voice.pad === i);
        if (mixer && !pad && (mode !== "prepare" || i !== firstEmpty)) return null;
        const controls = <>
          <button className={`pad ${pad ? "filled" : ""} ${playing ? "playing" : ""}`} data-color={pad?.color ?? "neutral"}
            disabled={busy || mode === "stopped" || (active && !pad?.enabled)}
            data-drop-pad={mode === "prepare" ? i : undefined}
            draggable={mode === "prepare" && !!pad && !busy}
            aria-pressed={mode === "prepare" ? selected === i : undefined}
            onClick={() => { if (mode === "prepare") void editPad(i); else void playPad(pageIndex, i); }}
            onDragStart={event => event.dataTransfer.setData("application/x-audio-clip-pad", String(i))}
            onDragOver={event => {
              if (mode === "prepare" && event.dataTransfer.types.includes("application/x-audio-clip-pad")) {
                event.preventDefault();
                event.currentTarget.classList.add("drop-target");
              }
            }}
            onDragLeave={event => event.currentTarget.classList.remove("drop-target")}
            onDragEnd={() => document.querySelectorAll(".drop-target").forEach(element => element.classList.remove("drop-target"))}
            onDrop={event => {
              event.currentTarget.classList.remove("drop-target");
              if (mode !== "prepare" || busy) return;
              const value = event.dataTransfer.getData("application/x-audio-clip-pad");
              if (!value) return;
              event.preventDefault();
              const from = Number(value);
              if (!Number.isInteger(from) || from < 0 || from >= (page?.pads.length ?? 0) || from === i) return;
              void swapClips(from, i);
            }}>
            <strong title={pad?.name}>{pad?.name ?? (mode === "prepare" ? "音源を追加" : "空き")}</strong>
            {pad && <small>{pad.kind === "bgm" ? "BGM" : "効果音"}{pad.key && ` · ${pad.key}`}{playing && (playing.paused ? " · 一時停止" : " · 再生中")}</small>}
            {padErrors[key] && !mixer && <small className="pad-error">{padErrors[key]}</small>}
          </button>
          {active && pad && (mixer || pad.enabled) && <div className="cue-actions">
            {(mixer || playing) && <small className="cue-status" title={padErrors[key]}>{padErrors[key] ? "再生エラー" : playing?.paused ? "一時停止中" : playing ? `${playing.looping ? "次のループまで" : "残り"} ${Math.ceil(playing.remainingSeconds)}秒` : cueEdits[key] ? `次回 ${cueEdits[key].startSeconds.toFixed(2)}秒から` : pad.enabled ? "待機中" : "無効"}</small>}
            {mixer && <button disabled={!playing} onClick={() => playing?.paused ? void playPad(pageIndex, i) : void pausePad(pageIndex, i)}>{playing?.paused ? "再開" : "一時停止"}</button>}
            {(mixer || playing) && <button disabled={!playing} onClick={() => {
              if (mixer && retainOnStop[key] && !playing?.paused) void pausePad(pageIndex, i);
              else void stopPad(pageIndex, i);
            }}>{mixer && playing?.paused ? "リセット" : "停止"}</button>}
            {!mixer && <button disabled={!pad.enabled || !monitorDeviceId || busy} onClick={() => void auditionPad(pageIndex, i)}>試聴</button>}
            <button disabled={!pad.enabled || busy || adjustmentPending || adjusting !== null}
              aria-haspopup={mixer ? undefined : "dialog"} onClick={() => {
              setCueEditError("");
              setInlineCueDraft(mixer ? { ...pad, ...cueEdits[key] } : null);
              setAdjusting({ page: pageIndex, pad: i });
            }}>{adjusting?.page === pageIndex && adjusting.pad === i ? "編集中" : "編集"}</button>
            {!mixer && cueEdits[key] && <small>次回 {cueEdits[key].startSeconds.toFixed(2)}秒から</small>}
          </div>}

        </>;
        if (mixer) {
          const previous = page.pads.slice(0, i).reduce((previous, item, index) => item ? index : previous, -1);
          const next = page.pads.findIndex((item, index) => !!item && index > i);
          const reorder = mode === "prepare" && pad && <div className="actions mixer-order" aria-label="クリップの順序">
            <button disabled={busy || previous < 0} onClick={() => void swapClips(i, previous)} aria-label={`${pad.name}を左へ`}>← 左へ</button>
            <button disabled={busy || next < 0} onClick={() => void swapClips(i, next)} aria-label={`${pad.name}を右へ`}>右へ →</button>
          </div>;
          const stopBehavior = pad && <label className="mixer-stop-option">停止時
            <select value={retainOnStop[key] ? "resume" : "reset"} onChange={event => {
              const retain = event.target.value === "resume";
              setRetainOnStop(current => ({ ...current, [key]: retain }));
            }}><option value="reset">開始位置に戻る</option><option value="resume">その位置を保持</option></select>
          </label>;
          return <MixerStrip key={key} controls={controls} settings={<>{reorder}{stopBehavior}{clipEditor(i, true)}</>} />;
        }
        return <section className="cue" key={key}>{controls}</section>;
      });
  }

  const editTarget = adjusting && project?.pages[adjusting.page]?.pads[adjusting.pad];

  async function applyCueEdit(edit: CueEdit) {
    const token = generation.current;
    if (!adjusting || token === null || adjustmentPending) return;
    const { page, pad } = adjusting;
    setAdjustmentPending(true);
    setCueEditError("");
    try {
      const { startSeconds, endSeconds, fadeInMs, fadeOutMs, gain, looping, repeat } = edit;
      const settings = { startSeconds, endSeconds, fadeInMs, fadeOutMs, gain, looping, repeat };
      await invoke("prepare_cue_edit", { page, pad, generation: token, edit: settings, applyToPlaying: inlineCueDraft !== null });
      if (generation.current !== token) return;
      setCueEdits(current => ({ ...current, [`${page}-${pad}`]: settings }));
      setAdjusting(null);
      setInlineCueDraft(null);
    } catch (error) {
      if (generation.current === token) setCueEditError(String(error));
    } finally {
      setAdjustmentPending(false);
    }
  }

  return <main className={project ? `console has-project${rowLayout ? " row-mode" : ""}` : "console"}>
    <div className={mode === "prepare" ? undefined : "performance-header"}>
      <header className="console-header">
        <div className="console-title">
          <h1>Audio Clip DJ</h1>
          <span className="status" role="status">{mode === "prepare" && !preparationStopped ? "素材設定" : mode === "rehearsal" ? "リハーサル" : mode === "live" ? "本番中" : `全停止中：${stopReason}`}</span>
        </div>
        <div className="actions console-tools">
          {mode === "prepare" && <><button disabled={busy} onClick={() => void chooseProject(true)}>新規作成</button><button disabled={busy} onClick={() => void chooseProject(false)}>開く</button><button disabled={busy} onClick={refreshOutputs}>環境設定</button></>}
          <div className="actions emergency-controls" role="group" aria-label="全停止と再開">
            <button className="emergency" onClick={stopAll}>全停止 <kbd>Esc</kbd></button>
            <button disabled={busy || !(mode === "stopped" || (mode === "prepare" && preparationStopped))} onClick={() => {
              if (recoveryPending) {
                if (mode === "prepare") void startPerformance();
                else { openPreferences(); void leavePerformance(); }
              } else if (mode === "prepare") void resumePreparation();
              else void resumePerformance();
            }}>{recoveryPending && mode === "stopped" ? "復帰の出力設定" : "操作を再開"}</button>
          </div>
        </div>
      </header>
      {project && <div className="transport">
        {mode === "prepare" && !recoveryPending && <>
          <label className="check rehearsal-option"><input type="checkbox" checked={rehearseFirst} disabled={busy} onChange={event => setRehearseFirst(event.target.checked)} />リハーサルを行う</label>
          <button className="primary" disabled={busy || preparationStopped} onClick={startPerformance}>{rehearseFirst ? "リハーサルを開始" : "本番を開始"}</button>
        </>}
        {(mode === "rehearsal" || mode === "live") && <label className="check rehearsal-option">
          <input type="checkbox" checked={mode === "rehearsal"} disabled={busy} onChange={event => {
            if (generation.current === null) return;
            if (event.target.checked) {
              setRehearseFirst(true);
              previousMode.current = "rehearsal";
              setMode("rehearsal");
            } else void enterLive();
          }} />リハーサルモード
        </label>}
        {mode !== "prepare" && !recoveryPending && <button disabled={busy} onClick={leavePerformance}>素材設定に戻る</button>}
        <span>出力先 {output?.backend ? `${output.backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : output.backend} / ` : ""}{outputs.find(device => device.id === outputId)?.name || (outputId ? "選択済み" : "未選択")}{outputId ? ` / 出力 ${firstChannel + 1}–${firstChannel + 2}` : ""}{appliedRate !== null ? ` / ${appliedRate} Hz` : ""}{mode !== "prepare" && playback?.callbackFrames != null ? ` / バッファ ${playback.callbackFrames} フレーム（実測）` : ""}</span>{mode !== "prepare" && <><label className="master">マスター {Math.round(master * 100)}%<input type="range" min="0" max="1" step="0.01" value={master} onChange={e => { const value = Number(e.target.value); setMaster(value); void invoke("set_master", { gain: value }).catch(error => setMessage(String(error))); }} /></label><label className="master">BGM {Math.round(bgmGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={bgmGain} onChange={e => { const value = Number(e.target.value); setBgmGain(value); void invoke("set_group_gain", { bgm: true, gain: value }).catch(error => setMessage(String(error))); }} /></label><label className="master">効果音 {Math.round(effectGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={effectGain} onChange={e => { const value = Number(e.target.value); setEffectGain(value); void invoke("set_group_gain", { bgm: false, gain: value }).catch(error => setMessage(String(error))); }} /></label><meter min="0" max="1" value={playback?.peak ?? 0} aria-label="出力レベル" /></>}</div>}
      {performanceOpen && message && <div className="message" role="status">{message}</div>}
    </div>
    {mode === "prepare" && showOutputs && settingsRoot && createPortal(<section className="output-settings"><h2>環境設定・出力機器</h2><p>このコンピュータで使う会場用機器と試聴用機器を選択します。サンプルレートとバッファは機器の推奨値が初期値となり、実際に適用したサンプルレートを再生開始後に表示します。</p><label>会場用の出力方式
      <select value={outputBackend} disabled={busy} onChange={event => {
        setOutputBackendChoice(event.target.value);
        selectVenueDevice("");
      }}>
        {!outputBackends.length && <option value="">利用できる方式がありません</option>}
        {outputBackends.map(backend => <option key={backend} value={backend}>{backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : backend}</option>)}
      </select>
    </label><label>会場用機器
      <select value={outputId} disabled={busy || !outputBackend} onChange={event => selectVenueDevice(event.target.value)}>
        <option value="">選択してください</option>
        {outputId && !devicesForBackend.some(device => device.id === outputId) && <option value={outputId}>保存した機器が見つかりません</option>}
        {devicesForBackend.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
      </select>
    </label>{output && <label>会場用チャンネル<select value={firstChannel} disabled={busy} onChange={e => { const value = Number(e.target.value); endOutputTest(); setAppliedRate(null); setFirstChannel(value); localStorage.setItem(`outputChannel:${outputId}`, String(value)); }}>{!Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).includes(firstChannel) && <option value={firstChannel}>保存したチャンネルが見つかりません</option>}{Array.from({ length: Math.floor(channelCount / 2) }, (_, index) => index * 2).map(channel => <option key={channel} value={channel}>出力 {channel + 1}–{channel + 2}</option>)}</select></label>}{outputs.filter(device => device.id === outputId).map(device => <p key={device.id}>対応形式 {device.configurations.map(config => `${config.channels}ch ${config.minSampleRate}–${config.maxSampleRate} Hz ${config.sampleFormat}`).join(" / ") || "取得できません"}</p>)}<button disabled={busy || !output || firstChannel < 0 || firstChannel % 2 !== 0 || firstChannel + 2 > channelCount} {...testButton(false)}>{output ? `${output.name} の出力 ${firstChannel + 1}–${firstChannel + 2} を押してテスト` : "押して会場出力をテスト"}</button> <button disabled={busy} onClick={refreshOutputs}>再検出</button>{message && <p role="status">{message}</p>} <div className="monitor-settings"><h3>試聴出力</h3><p>会場と重ならない端子で音源を試聴できます。試聴の機器が切れても会場出力は継続します。</p><label>試聴用機器<select value={monitorDeviceId} disabled={busy} onChange={e => { endOutputTest(); setMonitorDeviceId(e.target.value); localStorage.setItem("monitorDeviceId", e.target.value); setMonitorFirstChannel(Number(localStorage.getItem(`monitorChannel:${e.target.value}`) || "0")); setMonitorAppliedRate(null); setMonitorStatus(null); }}><option value="">未選択</option>{outputs.filter(device => !device.id.startsWith("exclusive:")).map(device => <option key={device.id} value={device.id}>{device.backend.toLowerCase() === "wasapi" ? "WASAPI 共有" : device.backend} / {device.name}</option>)}</select></label>{monitorOutput && <label>試聴用チャンネル<select value={monitorFirstChannel} disabled={busy} onChange={e => { endOutputTest(); setMonitorFirstChannel(Number(e.target.value)); localStorage.setItem(`monitorChannel:${monitorDeviceId}`, String(e.target.value)); setMonitorAppliedRate(null); }}>{(monitorFirstChannel < 0 || monitorFirstChannel % 2 !== 0 || monitorFirstChannel + 2 > monitorChannelCount) && <option value={monitorFirstChannel}>保存したチャンネルが見つかりません</option>}{Array.from({ length: Math.floor(monitorChannelCount / 2) }, (_, index) => index * 2).map(channel => <option key={channel} value={channel}>{outputId.replace(/^exclusive:/, "") === monitorDeviceId && channel === firstChannel ? `出力 ${channel + 1}–${channel + 2}（会場使用中）` : `出力 ${channel + 1}–${channel + 2}`}</option>)}</select></label>}{monitorConflict && <p className="conflict" role="alert">試聴用チャンネルは会場用チャンネルと重なっています。別の端子を選択してください。</p>}{!monitorConflict && monitorFirstChannel % 2 !== 0 && <p className="conflict" role="alert">ステレオのチャンネルペアを選択してください。</p>}<label className="master">試聴音量 {Math.round(monitorGain * 100)}%<input type="range" min="0" max="1" step="0.01" value={monitorGain} disabled={busy} onChange={e => { const value = Number(e.target.value); setMonitorGain(value); localStorage.setItem("monitorGain", String(value)); }} /></label>{monitorAppliedRate !== null && <small>試聴の適用サンプルレート {monitorAppliedRate} Hz</small>}{monitorStatus?.failed && <small className="conflict">試聴出力に異常があります（会場出力は継続中）</small>}<button disabled={busy || !monitorOutput || monitorConflict || monitorFirstChannel < 0 || monitorFirstChannel + 2 > monitorChannelCount} {...testButton(true)}>{monitorOutput ? `${monitorOutput.name} の出力 ${monitorFirstChannel + 1}–${monitorFirstChannel + 2} を押してテスト` : "押して試聴出力をテスト"}</button>{monitorActive && <button disabled={busy} onClick={() => void stopMonitor()}>試聴を停止</button>}<button onClick={closePreferences}>閉じる</button></div></section>, settingsRoot)}
    {nameDialog && <div className="modal-backdrop"><form className="modal" onSubmit={event => { event.preventDefault(); void submitName(); }}><h2>{nameDialog.kind === "project" ? "プロジェクト名" : "ページ名"}</h2><label>名前<input autoFocus value={nameDialog.value} onChange={event => setNameDialog({ ...nameDialog, value: event.target.value })} /></label><div className="actions"><button type="submit" className="primary" disabled={busy || !nameDialog.value.trim()}>{nameDialog.kind === "renamePage" ? "保存" : "作成"}</button><button type="button" disabled={busy} onClick={() => setNameDialog(null)}>キャンセル</button></div></form></div>}
    {!performanceOpen && message && <div className="message" role="status">{message}</div>}
    {!performanceOpen && preparationErrors.length > 0 && <section aria-labelledby="preparation-errors">
      <h2 id="preparation-errors">音源の準備エラー</h2>
      <ul>{preparationErrors.map(error => <li key={`${error.page}-${error.pad}`}>
        <button disabled={busy} onClick={() => void editPad(error.pad, error.page)}>
          {project?.pages[error.page]?.name} / {error.name} を開く
        </button> <span>{error.reason}</span>
      </li>)}</ul>
    </section>}
    {!project ? <section className="empty"><h2>プロジェクトを開く</h2><p>公演ごとにフォルダを作成し、音源とパッドの設定を保存します。</p><div className="actions empty-actions"><button onClick={() => chooseProject(false)} disabled={busy}>既存のプロジェクトを開く</button><button onClick={() => chooseProject(true)} disabled={busy}>新規プロジェクト</button></div></section> : <>
      <div className="toolbar"><strong title={directory}>{project.name}</strong><div className="tabs">{project.pages.map((p, i) => <button disabled={busy || adjustmentPending} className={i === pageIndex ? "active" : ""} key={i} onClick={() => void selectPage(i)}>{p.name}</button>)}{mode === "prepare" && <><button disabled={busy} onClick={addPage}>＋ ページ</button><button disabled={busy || !page} onClick={() => {
        if (page) setNameDialog({ kind: "renamePage", page: pageIndex, value: page.name });
      }}>ページ名を変更</button></>}</div></div>
      <section className="scene-tools">
        <div className="actions"><button onClick={() => { localStorage.setItem("cue-layout", rowLayout ? "grid" : "row"); setRowLayout(!rowLayout); }}>{rowLayout ? "パッド表示" : "横1列表示"}</button>
        {mode === "prepare" && <button onClick={() => { setNotes(page?.notes ?? ""); setEditingNotes(!editingNotes); }}>{editingNotes ? "メモ編集を閉じる" : "台詞・進行メモを編集"}</button>}</div>
        {page?.notes && <p className="scene-notes">{page.notes}</p>}
      {mode !== "prepare" && playback?.playing.filter(voice => voice.page !== pageIndex).map(voice =>
        <div className="actions off-scene" key={`${voice.page}-${voice.pad}`}><span>{project.pages[voice.page]?.name} / {voice.name} · {voice.looping ? "次のループまで" : "残り"} {Math.ceil(voice.remainingSeconds)}秒</span><button onClick={() => void stopPad(voice.page, voice.pad)}>停止</button></div>)}
      </section>
      {mode === "prepare" && editingNotes && <form className="notes-editor" onSubmit={event => {
        event.preventDefault();
        void run(async () => {
          await flushDraft();
          const next = structuredClone(projectRef.current!);
          next.pages[pageIndex].notes = notes;
          await persist(next);
          setEditingNotes(false);
          setMessage("シーンメモを保存しました");
        });
      }}><label>{page?.name}の台詞・進行メモ<textarea rows={2} value={notes} onChange={event => setNotes(event.target.value)} /></label><button disabled={busy}>保存</button></form>}
      {rowLayout
        ? <ClipMixer count={page?.pads.filter(Boolean).length ?? 0}>{renderClips(true)}</ClipMixer>
        : <div className={mode === "prepare" ? "pad-workspace with-editor" : "pad-workspace"}>
          <div className="pad-scroll" tabIndex={0} aria-label="パッド一覧"><div className="cue-grid">{renderClips(false)}</div></div>
          {mode === "prepare" && selected !== null && <PadEditor>{clipEditor(selected, false)}</PadEditor>}
        </div>}
    </>}
    {adjusting && !inlineCueDraft && editTarget && (mode === "live" || mode === "rehearsal") && <CueEditor
      key={`${adjusting.page}-${adjusting.pad}`} directory={directory}
      pad={{ ...editTarget, ...cueEdits[`${adjusting.page}-${adjusting.pad}`] }}
      pending={adjustmentPending} error={cueEditError} onApply={applyCueEdit}
      onClose={() => setAdjusting(null)} onStopAll={stopAll} />}
  </main>;
}
export default App;
