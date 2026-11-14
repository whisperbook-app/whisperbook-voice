use std::io::{Read, Write};
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["describe"] {
        println!("{}", whisperbook_voice::describe());
        return Ok(());
    }
    if args == ["supertonic3-pack"] {
        println!("{}", whisperbook_voice::supertonic::pack());
        return Ok(());
    }
    if args == ["piper-fr-pack"] {
        println!("{}", whisperbook_voice::piper::pack());
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("install-piper-fr") {
        if args.len() < 9
            || args[1] != "--store"
            || args[3] != "--archives"
            || args[5] != "--runtime"
            || (args.len() - 7) % 2 != 0
        {
            return Err("usage: install-piper-fr --store PATH --archives DIRECTORY --runtime PIPER_C_API_LIBRARY --dependency ONNX_RUNTIME [--dependency LIBRARY]".into());
        }
        let mut dependencies = vec![];
        for pair in args[7..].chunks(2) {
            if pair[0] != "--dependency" {
                return Err("Expected --dependency LIBRARY".into());
            }
            dependencies.push(std::path::PathBuf::from(&pair[1]));
        }
        println!(
            "{}",
            whisperbook_voice::piper::install(
                args[2].as_ref(),
                args[4].as_ref(),
                args[6].as_ref(),
                &dependencies
            )?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("install-supertonic3") {
        if args.len() < 9
            || args[1] != "--store"
            || args[3] != "--models"
            || args[5] != "--runtime"
            || (args.len() - 7) % 2 != 0
        {
            return Err("usage: install-supertonic3 --store PATH --models DIRECTORY --runtime C_API_LIBRARY --dependency ONNX_RUNTIME [--dependency LIBRARY]".into());
        }
        let mut dependencies = vec![];
        for pair in args[7..].chunks(2) {
            if pair[0] != "--dependency" {
                return Err("Expected --dependency LIBRARY".into());
            }
            dependencies.push(std::path::PathBuf::from(&pair[1]));
        }
        println!(
            "{}",
            whisperbook_voice::supertonic::install(
                std::path::Path::new(&args[2]),
                std::path::Path::new(&args[4]),
                std::path::Path::new(&args[6]),
                &dependencies
            )?
        );
        return Ok(());
    }
    if args.len() != 3 || args[0] != "execute" || args[1] != "--store" {
        return Err("usage: whisperbook-voice describe | execute --store PATH".into());
    }
    let mut input = String::new();
    std::io::stdin()
        .take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut input)?;
    if input.len() > 4 * 1024 * 1024 {
        return Err("Invocation exceeds 4 MiB".into());
    }
    let mut output = std::io::stdout().lock();
    let mut write_error = None;
    let result = whisperbook_voice::execute_json(&input, &args[2], Default::default(), |v| {
        if let Err(e) = writeln!(output, "{v}").and_then(|_| output.flush()) {
            write_error = Some(e);
        }
    });
    if let Some(e) = write_error {
        return Err(e.into());
    }
    result.map_err(Into::into)
}
