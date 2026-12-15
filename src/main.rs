use std::path::{Path, PathBuf};
use whisperbook_wire::cli::run_cli;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("supertonic3-pack") => {
            println!("{}", whisperbook_voice::supertonic::pack());
        }
        Some("install-supertonic3") => {
            if let Err(e) = run_install_supertonic(&args) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        #[cfg(feature = "piper")]
        Some("piper-fr-pack") => {
            println!("{}", whisperbook_voice::piper::pack());
        }
        #[cfg(feature = "piper")]
        Some("install-piper-fr") => {
            if let Err(e) = run_install_piper(&args) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        _ => {
            let code = run_cli(
                &args,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
                std::io::stderr().lock(),
                || Ok(whisperbook_voice::describe()),
                whisperbook_voice::execute_context,
            );
            std::process::exit(code);
        }
    }
}

fn run_install_supertonic(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 9
        || args[1] != "--store"
        || args[3] != "--models"
        || args[5] != "--runtime"
        || !(args.len() - 7).is_multiple_of(2)
    {
        return Err("usage: install-supertonic3 --store PATH --models DIRECTORY --runtime C_API_LIBRARY --dependency ONNX_RUNTIME [--dependency LIBRARY]".into());
    }
    let mut dependencies = Vec::new();
    for pair in args[7..].chunks(2) {
        if pair[0] != "--dependency" {
            return Err("expected --dependency LIBRARY".into());
        }
        dependencies.push(PathBuf::from(&pair[1]));
    }
    let out = whisperbook_voice::supertonic::install(
        Path::new(&args[2]),
        Path::new(&args[4]),
        Path::new(&args[6]),
        &dependencies,
    )?;
    println!("{out}");
    Ok(())
}

#[cfg(feature = "piper")]
fn run_install_piper(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 9
        || args[1] != "--store"
        || args[3] != "--archives"
        || args[5] != "--runtime"
        || !(args.len() - 7).is_multiple_of(2)
    {
        return Err("usage: install-piper-fr --store PATH --archives DIRECTORY --runtime PIPER_C_API_LIBRARY --dependency ONNX_RUNTIME [--dependency LIBRARY]".into());
    }
    let mut dependencies = Vec::new();
    for pair in args[7..].chunks(2) {
        if pair[0] != "--dependency" {
            return Err("expected --dependency LIBRARY".into());
        }
        dependencies.push(PathBuf::from(&pair[1]));
    }
    let out = whisperbook_voice::piper::install(
        Path::new(&args[2]),
        Path::new(&args[4]),
        Path::new(&args[6]),
        &dependencies,
    )?;
    println!("{out}");
    Ok(())
}
