use crate::project::Project;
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
    let mut output = NamedTempFile::new_in(&assets).map_err(|e| e.to_string())?;
    if io::copy(&mut input, &mut output).map_err(|e| e.to_string())? == 0 {
        return Err("空のファイルは取り込めません".into());
    }
    output
        .flush()
        .and_then(|_| output.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    let name = format!("{}.{}", Uuid::new_v4(), extension);
    output
        .persist_noclobber(assets.join(&name))
        .map_err(|e| e.error.to_string())?;
    Ok(name)
}

pub fn missing_assets(directory: &Path, project: &Project) -> Vec<String> {
    project
        .pages
        .iter()
        .flat_map(|page| {
            page.pads
                .iter()
                .flatten()
                .filter(|pad| pad.enabled && !directory.join("assets").join(&pad.asset).is_file())
                .map(move |pad| format!("{} / {}", page.name, pad.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Page;
    #[test]
    fn project_round_trip_and_import() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project {
            version: 1,
            output_roles: crate::project::output_roles(),
            name: "公演".into(),
            pages: vec![Page {
                name: "本編".into(),
                pads: vec![None; 16],
            }],
        };
        save(dir.path(), &project).unwrap();
        assert_eq!(load(dir.path()).unwrap().name, "公演");
        let source = dir.path().join("source.wav");
        fs::write(&source, b"test").unwrap();
        let name = import_asset(dir.path(), &source).unwrap();
        assert_eq!(
            fs::read(dir.path().join("assets").join(name)).unwrap(),
            b"test"
        );
        fs::write(&source, []).unwrap();
        assert!(import_asset(dir.path(), &source).is_err());
        assert_eq!(load(dir.path()).unwrap().name, "公演");
    }
}
