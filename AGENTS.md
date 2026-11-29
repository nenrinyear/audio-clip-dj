# Project guidance

Audio Clip DJ is a macOS and Windows soundboard for live events, built with Rust and Tauri.

## Live audio safety

- Keep playback and mixing in Rust. A stop-all command takes precedence over queued playback commands and prevents playback until the operator explicitly resumes.
- Never automatically switch the live output device or restart playback after a device failure, sleep, or application restart.
- Keep live output configuration locked during a performance. Identify the selected backend, device, and channels in the interface.
- Do not perform file I/O, decoding, blocking locks, or allocation in the audio callback.
- Test device failure, stop/play races, and output routing on real hardware for each supported backend before claiming production readiness.

## Development

- Preserve project portability between macOS and Windows. Keep machine-specific audio device assignments out of portable project data.
- Run relevant Rust and frontend checks before committing. Document checks that require unavailable hardware.
- Keep changes focused and commit in reviewable increments. Commit completed work for each task unless the user explicitly requests otherwise.
