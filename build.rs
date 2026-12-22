use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/lipi_icon.ico");
    println!("cargo:rerun-if-changed=assets/lipi_icon.rc");
    println!("cargo:rerun-if-changed=assets/lipi_icon.png");

    #[cfg(target_os = "windows")]
    embed_windows_icon();
}

#[cfg(target_os = "windows")]
fn embed_windows_icon() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc_file = manifest_dir.join("assets").join("lipi_icon.rc");
    let ico_file = manifest_dir.join("assets").join("lipi_icon.ico");
    if !rc_file.exists() || !ico_file.exists() {
        println!("cargo:warning=Icon files missing; skipping Windows icon embedding");
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping Windows icon embedding");
        return;
    };

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res_file = out_dir.join("lipi_icon.res");

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!(
                "cargo:rustc-link-arg-bin=lipi_pdf_editor={}",
                res_file.display()
            );
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe exited with status {s}; icon not embedded");
        }
        Err(err) => {
            println!("cargo:warning=Failed to invoke rc.exe: {err}");
        }
    }
}

#[cfg(target_os = "windows")]
fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(output) = Command::new("where").arg("rc.exe").output()
        && output.status.success()
        && let Some(line) = String::from_utf8_lossy(&output.stdout).lines().next()
    {
        let p = PathBuf::from(line.trim());
        if p.exists() {
            return Some(p);
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_bin) {
        let mut candidates: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.exists())
            .collect();
        candidates.sort();
        return candidates.pop();
    }

    None
}
