export type Pad = { name: string; asset: string; kind: "bgm" | "effect"; color: "neutral" | "blue" | "green" | "amber" | "red" | "purple"; key: string | null; gain: number; startSeconds: number; endSeconds: number | null; looping: boolean; repeat: "ignore" | "restart"; fadeMs: number; fadeInMs?: number | null; fadeOutMs?: number | null; enabled: boolean };
export type OutputDevice = { backend: string; id: string; name: string; configurations: { channels: number; minSampleRate: number; maxSampleRate: number; sampleFormat: string }[] };
export type PlaybackStatus = { failed: boolean; failureReason: string | null; peak: number; callbackFrames: number | null; errors: { page: number; pad: number; name: string; reason: string }[]; playing: { page: number; pad: number; name: string; remainingSeconds: number; positionSeconds: number; paused: boolean; peak: number; looping: boolean; bgm: boolean }[] };
export type Page = { name: string; notes?: string; pads: (Pad | null)[] };
export type Project = { version: number; name: string; pages: Page[]; outputRoles: ["venue", "monitor"] | ["monitor", "venue"] };


export type MonitorStatus = { failed: boolean; playing: boolean; appliedRate: number | null; elapsedSeconds: number; token: number; paused: boolean; peak: number };
