use std::path::PathBuf;

pub fn get_folder_name(path: PathBuf) -> Option<String> {
    if let Some(last) = path.components().next_back() {
        let last_str = last.as_os_str().to_string_lossy().into_owned();
        return Some(last_str);
    }
    None
}
