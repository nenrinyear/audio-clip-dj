import { useEffect, useRef, useState } from "react";
import { Waveform } from "./Waveform";
import type { Pad } from "./types";

export type CueEdit = Pick<Pad, "startSeconds" | "endSeconds" | "fadeInMs" | "fadeOutMs" | "gain" | "looping" | "repeat">;

type Props = {
  directory: string;
  pad: Pad;
  pending: boolean;
  error: string;
  onApply: (edit: CueEdit) => void;
  onClose: () => void;
  onStopAll: () => void;
};

export function CueEditor({ directory, pad, pending, error, onApply, onClose, onStopAll }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);

  const [edit, setEdit] = useState<CueEdit>(pad);
  const [marker, setMarker] = useState<"start" | "end">("start");
  const validRange = edit.endSeconds === null || edit.endSeconds > edit.startSeconds;
  return <dialog ref={dialog} className="modal cue-editor" aria-labelledby="cue-editor-title" onCancel={event => {
    event.preventDefault();
    onStopAll();
  }}>
    <form onSubmit={event => {
      event.preventDefault();
      if (!pending && validRange) {
        const { startSeconds, endSeconds, fadeInMs, fadeOutMs, gain, looping, repeat } = edit;
        onApply({ startSeconds, endSeconds, fadeInMs, fadeOutMs, gain, looping, repeat });
      }
    }}>
      <header>
        <h2 id="cue-editor-title">{pad.name}の次回再生を編集</h2>
        <button type="button" className="emergency" onClick={onStopAll}>全停止 <kbd>Esc</kbd></button>
      </header>
      <fieldset disabled={pending} className="cue-editor-fields">
        <div className="actions">
          <button type="button" autoFocus aria-pressed={marker === "start"} onClick={() => setMarker("start")}>開始点を選ぶ</button>
          <button type="button" aria-pressed={marker === "end"} onClick={() => setMarker("end")}>終了点を選ぶ</button>
        </div>
        <Waveform directory={directory} pad={{ ...pad, ...edit }} disabled={pending} marker={marker}
          onStart={seconds => setEdit(current => ({
            ...current,
            ...(marker === "start" ? { startSeconds: seconds } : { endSeconds: seconds }),
          }))} />
        <div className="cue-editor-grid">
          <label>開始（秒）<input type="number" required min="0" step="any" value={edit.startSeconds}
            onChange={event => setEdit({ ...edit, startSeconds: Number(event.target.value) })} /></label>
          <label>終了（秒・任意）<input type="number" min="0" step="any" value={edit.endSeconds ?? ""}
            onChange={event => setEdit({ ...edit, endSeconds: event.target.value === "" ? null : Number(event.target.value) })} /></label>
          <label>フェードイン（ms）<input type="number" required min="0" max="4294967295"
            value={edit.fadeInMs ?? (pad.kind === "bgm" ? pad.fadeMs : 0)}
            onChange={event => setEdit({ ...edit, fadeInMs: Number(event.target.value) })} /></label>
          <label>フェードアウト（ms）<input type="number" required min="0" max="4294967295"
            value={edit.fadeOutMs ?? pad.fadeMs}
            onChange={event => setEdit({ ...edit, fadeOutMs: Number(event.target.value) })} /></label>
        </div>
      </fieldset>
      {(error || !validRange) && <p role="alert">{error || "終了位置は開始位置より後に設定してください。"}</p>}
      <div className="actions">
        <button className="primary" disabled={pending || !validRange}>{pending ? "音源を準備中…" : "次回の再生に適用"}</button>
        <button type="button" disabled={pending} onClick={onClose}>キャンセル</button>
      </div>
    </form>
  </dialog>;
}
