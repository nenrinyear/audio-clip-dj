use crate::project::{PadError, Project};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const MANIFEST: &str = "project.json";

pub fn load(directory: &Path) -> Result<Project, String> {
    let bytes =
        fs::read(directory.join(MANIFEST)).map_err(|e| format!("プロジェクトを開けません: {e}"))?;
    let project: Project =
        serde_json::from_slice(&bytes).map_err(|e| format!("プロジェクトを読み取れません: {e}"))?;
    project.validate()?;
    Ok(project)
}

pub fn save(directory: &Path, project: &Project) -> Result<(), String> {
    project.validate()?;
    fs::create_dir_all(directory.join("assets")).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(project).map_err(|e| e.to_string())?;
    let mut file = NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|_| file.flush())
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    file.persist(directory.join(MANIFEST))
        .map_err(|e| format!("保存できません: {}", e.error))?;
    Ok(())
}

pub fn import_asset(directory: &Path, source: &Path) -> Result<String, String> {
    let extension = source
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "wav" && extension != "mp3" {
        return Err("WAVまたはMP3を選択してください".into());
    }
    let assets = directory.join("assets");
    fs::create_dir_all(&assets).map_err(|e| e.to_string())?;
    let mut input = fs::File::open(source).map_err(|e| e.to_string())?;
    let mut output = tempfile::Builder::new()
        .suffix(&format!(".{extension}"))
        .tempfile_in(&assets)
        .map_err(|e| e.to_string())?;
    if io::copy(&mut input, &mut output).map_err(|e| e.to_string())? == 0 {
        return Err("空のファイルは取り込めません".into());
    }
    output.flush().map_err(|e| e.to_string())?;
    crate::stream_decode::validate(output.path())?;
    output.as_file().sync_all().map_err(|e| e.to_string())?;
    let name = format!("{}.{}", Uuid::new_v4(), extension);
    output
        .persist_noclobber(assets.join(&name))
        .map_err(|e| e.error.to_string())?;
    Ok(name)
}

pub fn missing_assets(directory: &Path, project: &Project) -> Vec<PadError> {
    let assets = directory.join("assets");
    let mut availability = std::collections::HashMap::new();
    let mut missing = Vec::new();
    for (page_index, page) in project.pages.iter().enumerate() {
        for (pad_index, pad) in page.pads.iter().enumerate() {
            let Some(pad) = pad.as_ref().filter(|pad| pad.enabled) else {
                continue;
            };
            if !*availability
                .entry(pad.asset.as_str())
                .or_insert_with(|| assets.join(&pad.asset).is_file())
            {
                missing.push(PadError {
                    page: page_index,
                    pad: pad_index,
                    name: pad.name.clone(),
                    reason: "音源ファイルが見つかりません".into(),
                });
            }
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Page;

    const WAV: &[u8] = b"RIFF\x28\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x80\x3e\x00\x00\x02\x00\x10\x00data\x04\x00\x00\x00\x00\x20\x00\x40";

    #[test]
    fn copied_project_can_play_imported_audio_without_original_files() {
        let source = tempfile::tempdir().unwrap();
        let original = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let wave = source.path().join("tone.wav");
        fs::write(&wave, WAV).unwrap();
        let asset = import_asset(original.path(), &wave).unwrap();
        let pad = serde_json::from_value(serde_json::json!({
            "name": "Cue", "asset": asset, "kind": "effect", "key": "q",
            "gain": 0.5, "startSeconds": 0.000125, "endSeconds": null,
            "looping": false, "fadeMs": 500, "enabled": true
        }))
        .unwrap();
        let mut pads = vec![None; 16];
        pads[9] = Some(pad);
        let project = Project {
            version: 1,
            name: "Portable show".into(),
            pages: vec![Page {
                notes: String::new(),
                name: "Main".into(),
                pads,
            }],
            output_roles: crate::project::output_roles(),
        };
        save(original.path(), &project).unwrap();
        fs::create_dir(destination.path().join("assets")).unwrap();
        for relative in [
            std::path::PathBuf::from("project.json"),
            std::path::PathBuf::from("assets").join(&asset),
        ] {
            fs::copy(
                original.path().join(&relative),
                destination.path().join(&relative),
            )
            .unwrap();
        }
        source.close().unwrap();
        original.close().unwrap();

        let restored = load(destination.path()).unwrap();
        assert!(missing_assets(destination.path(), &restored).is_empty());
        let pad = restored.pages[0].pads[9].as_ref().unwrap();
        assert_eq!(pad.key.as_deref(), Some("q"));
        assert_eq!(pad.gain, 0.5);
        let decoded =
            crate::decode::decode(&destination.path().join("assets").join(&pad.asset), 8_000)
                .unwrap();
        let start = (pad.start_seconds * 8_000.0) as usize * 2;
        assert_eq!(&decoded.clip.samples[start..], &[0.5, 0.5]);
    }

    #[test]
    fn project_round_trip_and_import() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project {
            version: 1,
            output_roles: crate::project::output_roles(),
            name: "公演".into(),
            pages: vec![Page {
                notes: String::new(),
                name: "本編".into(),
                pads: vec![None; 16],
            }],
        };
        save(dir.path(), &project).unwrap();
        assert_eq!(load(dir.path()).unwrap().name, "公演");
        let source = dir.path().join("source.wav");
        fs::write(&source, WAV).unwrap();
        let name = import_asset(dir.path(), &source).unwrap();
        assert_eq!(fs::read(dir.path().join("assets").join(name)).unwrap(), WAV);
        fs::write(&source, &WAV[..WAV.len() - 2]).unwrap();
        assert!(import_asset(dir.path(), &source).is_err());
        assert_eq!(fs::read_dir(dir.path().join("assets")).unwrap().count(), 1);
        assert_eq!(load(dir.path()).unwrap().name, "公演");
    }
}
