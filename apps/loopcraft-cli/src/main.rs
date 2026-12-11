//! `loopcraft-cli`: LoopCraft without a window.

use std::io::{BufReader, Write};

use loopcraft_audiofile::{WavFormat, decode, encode_wav};
use loopcraft_automation::{Backend, Bridge, Headless, serve};
use loopcraft_engine::package::{Format, Range, RenderOptions, Split, Tail};
use loopcraft_engine::{COMMANDS, Session};
use serde_json::{Value, json};

/// Prints a line to stdout. A closed pipe (`loopcraft-cli commands | head`) is not worth a
/// panic, which is what `println!` makes of it: the rest of the output is dropped.
macro_rules! say {
    ($($arg:tt)*) => {
        drop(writeln!(std::io::stdout(), $($arg)*))
    };
}

const USAGE: &str = "\
loopcraft-cli: LoopCraft without a window

usage:
  loopcraft-cli commands [--json]
      List every command with its parameters.
  loopcraft-cli info <project | --demo>
      Print a project's state as JSON.
  loopcraft-cli run [project | --demo] [-c '<command> [json params]']... [--script file.loopscript]... [--save [path]]
      Run commands on a project (a new one when none is given). A script holds one
      '<command> [json params]' per line, with variables, repeats and `stop if` (see
      docs/manual/scripts.md); each runs whole or not at all. Results are printed as JSON lines.
  loopcraft-cli render <project | --demo> <-o out.wav | -o out.flac | -o out.mp3 | --stems folder> [--pattern | --mode song|pattern]
                       [--rate hz] [--bits 16|24|32] [--kbps 128|160|192|256|320] [--tail seconds|cut|wrap] [--normalize dBFS]
      Render to a WAV file, to a lossless FLAC file (16 or 24 bits) when the output ends in .flac,
      or to an MP3 file (--kbps kbit/s, 192 unless given; at 32000, 44100 or 48000 Hz) when it ends in .mp3.
      --stems writes one WAV per mixer track into the folder instead. The song is rendered when
      the project has an arrangement, else (or with --pattern) its first pattern. --tail is how
      many seconds effects may ring on after the end (4), or `cut` to end on the last bar, or
      `wrap` to mix the remainder into the start for a seamless loop. --normalize brings the
      peak of each file to that level (0 or below).
  loopcraft-cli convert <audio file> <out.wav> [--bits 16|24|32]
      Decode WAV, AIFF, FLAC, MP3, Ogg Vorbis, AAC/M4A, ALAC or CAF and write WAV.
  loopcraft-cli convert <in.mid> <out.loopproj> [--split byTrack|byChannel|single] [--patterns one|perBars:N|byMarkers]
                        [--no-tempo] [--quantize ticks] [--soundfont file.sf2]
      Make a project of a MIDI file: a channel for each track (or MIDI channel, or one for all),
      one pattern (or one every N bars, or from marker to marker) with its clips, the file's
      tempo map (unless --no-tempo), time signature and markers. --soundfont plays every channel
      on that file's preset of its program instead of a built-in synth. What the project has no
      place for is listed as `dropped`, and warnings go to stderr.
  loopcraft-cli convert <in.loopproj | in.mid> <out.mid> [--what song|pattern] [--split single] [--expand]
      Write a MIDI file of a project (or of another MIDI file, read as above): the song when
      there is an arrangement, else (or with --what pattern) its first pattern; a track for each
      channel, or with --split single one track for all. --expand writes what is heard
      (arpeggios, echoes, layers, swing) instead of the notes as they are written.
  loopcraft-cli mcp [project | --demo] [--bridge <port> [--control-token <token> | --control-token-file <file>]]
      Serve the Model Context Protocol on stdio: headless, or bridged to a running
      app started with `loopcraft --control <port>` (adds the UI tools).
  loopcraft-cli control <port> <method> [json params] [--control-token <token> | --control-token-file <file>]
      Send one control-channel request to a running app and print the reply.
      A bridge signs in with the app's control token: the one `loopcraft --control` printed,
      or the file it was started with (`--control-token-file`). LOOPCRAFT_CONTROL_TOKEN and
      LOOPCRAFT_CONTROL_TOKEN_FILE stand in for the flags.
  loopcraft-cli --version
      Print the version.

--demo takes the name of a demo song (first-light, after-hours, rainy-window, tide-pools);
First Light without one.
";

/// Positional arguments and `--flag [value]` options, in order.
struct Args {
    positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

impl Args {
    /// `valued` lists the options that take a value.
    fn parse(args: impl Iterator<Item = String>, valued: &[&str]) -> Result<Self, String> {
        let mut out = Args { positional: Vec::new(), options: Vec::new() };
        let mut args = args.peekable();
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') {
                out.positional.push(arg);
            } else if valued.contains(&arg.as_str()) {
                let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
                out.options.push((arg, Some(value)));
            } else if arg == "--save" {
                // Optional value: the next argument unless it is another option.
                let value = args.next_if(|next| !next.starts_with('-'));
                out.options.push((arg, value));
            } else if arg == "--demo" {
                // Optional value: the next argument when it names a demo song (First Light without).
                let value = args.next_if(|next| loopcraft_engine::songs::find(next).is_some());
                out.options.push((arg, value));
            } else {
                out.options.push((arg, None));
            }
        }
        Ok(out)
    }

    fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(n, _)| n == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.options.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.as_deref())
    }

    fn number(&self, name: &str) -> Result<Option<f64>, String> {
        self.value(name).map(|v| v.parse::<f64>().map_err(|_| format!("{name} needs a number, not '{v}'"))).transpose()
    }
}

/// The flags that give the token a bridge signs in to a running app with.
const TOKEN: &str = "--control-token";
const TOKEN_FILE: &str = "--control-token-file";

/// The token `mcp --bridge` and `control` sign in with: the flags, else the environment.
fn bridge_token(args: &Args) -> Result<String, String> {
    loopcraft_automation::client_token(args.value(TOKEN).map(str::to_owned), args.value(TOKEN_FILE).map(std::path::PathBuf::from))
}

/// The session a subcommand works on: `--demo`, a project file, or a new project.
fn open(args: &Args) -> Result<Session, String> {
    let mut session = Session::default();
    if args.has("--demo") {
        session.execute("file.openDemo", &json!({"name": args.value("--demo")})).map_err(|e| e.to_string())?;
    } else if let Some(path) = args.positional.first() {
        let opened = session.execute("file.open", &json!({"path": path})).map_err(|e| e.to_string())?;
        for warning in opened["warnings"].as_array().into_iter().flatten() {
            eprintln!("warning: {}", warning.as_str().unwrap_or_default());
        }
    }
    Ok(session)
}

fn run(mut argv: impl Iterator<Item = String>) -> Result<(), String> {
    let sub = argv.next().unwrap_or_default();
    match sub.as_str() {
        "commands" => {
            let args = Args::parse(argv, &[])?;
            if args.has("--json") {
                say!("{}", Session::default().control("engine.commands", &Value::Null).and_then(Result::ok).unwrap_or_default());
            } else {
                for c in COMMANDS.iter() {
                    say!("{:<22} {:<28} {}", c.id, c.label, c.params);
                }
            }
        }
        "info" => say!("{:#}", open(&Args::parse(argv, &[])?)?.inspect()),
        "run" => {
            let args = Args::parse(argv, &["-c", "--script"])?;
            let mut session = open(&args)?;
            // Each -c line and each --script file runs as a script of its own (see `docs/manual/scripts.md`).
            for (name, value) in &args.options {
                let (params, source) = match (name.as_str(), value) {
                    ("-c", Some(line)) => (json!({"text": line}), "-c"),
                    ("--script", Some(path)) => (json!({"path": path}), path.as_str()),
                    _ => continue,
                };
                let ran = session.execute("script.run", &params).map_err(|e| format!("{source}: {e}"))?;
                for entry in ran["log"].as_array().into_iter().flatten() {
                    let command = entry["text"].as_str().unwrap_or_default().split_whitespace().next().unwrap_or_default();
                    say!("{}", json!({"line": entry["line"], "command": command, "result": entry["result"]["Ok"]}));
                }
            }
            if args.has("--save") {
                let saved = session.execute("file.save", &json!({"path": args.value("--save")})).map_err(|e| e.to_string())?;
                say!("{}", json!({"command": "file.save", "result": saved}));
            }
        }
        "render" => {
            let args = Args::parse(argv, &["-o", "--stems", "--bits", "--kbps", "--rate", "--mode", "--tail", "--normalize"])?;
            let stems = args.value("--stems");
            let path = stems.or(args.value("-o")).ok_or("render needs -o <out.wav | out.flac | out.mp3> or --stems <folder>")?;
            let defaults = RenderOptions::default();
            let (tail_mode, tail) = match args.value("--tail") {
                Some("cut") => (Tail::Cut, defaults.tail),
                Some("wrap") => (Tail::Wrap, defaults.tail),
                _ => (Tail::Leave, args.number("--tail")?.map_or(defaults.tail, |t| t as f32)),
            };
            let extension = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
            let options = RenderOptions {
                format: match extension.as_str() {
                    "flac" if stems.is_none() => Format::Flac,
                    "mp3" if stems.is_none() => Format::Mp3,
                    _ => Format::Wav,
                },
                mode: match args.value("--mode") {
                    _ if args.has("--pattern") => Range::Pattern,
                    Some(mode) => serde_json::from_value(json!(mode)).map_err(|_| format!("--mode is song or pattern, not '{mode}'"))?,
                    None => defaults.mode,
                },
                sample_rate: args.number("--rate")?.map_or(defaults.sample_rate, |r| r as u32),
                bits: args.number("--bits")?.map_or(defaults.bits, |b| b as u8),
                bitrate: args.number("--kbps")?.map_or(defaults.bitrate, |b| b as u32),
                tail_mode,
                tail,
                normalize: args.number("--normalize")?.map(|n| n as f32),
                split: if stems.is_some() { Split::Tracks } else { Split::Single },
                ..defaults
            };
            // The options are the command's parameters.
            let mut params = json!(options);
            params["path"] = json!(path);
            say!("{}", open(&args)?.execute("file.export", &params).map_err(|e| e.to_string())?);
        }
        "convert" => {
            let args = Args::parse(argv, &["--bits", "--split", "--patterns", "--quantize", "--soundfont", "--what"])?;
            let [input, output] = &args.positional[..] else { return Err("convert needs <input> <output>".into()) };
            let kind = |path: &str| match std::path::Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
                Some("mid" | "midi") => "midi",
                Some(loopcraft_engine::PROJECT_EXTENSION) => "project",
                _ => "audio",
            };
            // Notes, not sound: a MIDI file or a project in, a project or a MIDI file out.
            if (kind(input), kind(output)) != ("audio", "audio") {
                let mut session = Session::default();
                let mut run = |id: &str, params: Value| session.execute(id, &params).map_err(|e| e.to_string());
                let split = args.value("--split");
                let read = match kind(input) {
                    "midi" => run(
                        "file.importMidi",
                        json!({
                            "path": input, "mode": "newProject", "split": split, "patterns": args.value("--patterns"), "tempo": !args.has("--no-tempo"),
                            "quantize": args.number("--quantize")?, "soundfont": args.value("--soundfont"),
                        }),
                    )?,
                    "project" => run("file.open", json!({"path": input}))?,
                    _ => {
                        return Err(format!(
                            "convert makes a project or a MIDI file of a MIDI file or a project: '{input}' is neither (see `render` for sound)"
                        ));
                    }
                };
                let written = match kind(output) {
                    "midi" => run(
                        "file.exportMidi",
                        json!({"path": output, "what": args.value("--what"), "split": split.filter(|s| *s == "single"), "expand": args.has("--expand")}),
                    )?,
                    "project" => run("file.save", json!({"path": output}))?,
                    _ => {
                        return Err(format!(
                            "convert writes a project (.{}) or a MIDI file (.mid) of '{input}': see `render` for sound",
                            loopcraft_engine::PROJECT_EXTENSION
                        ));
                    }
                };
                for warning in [&read, &written].iter().flat_map(|answer| answer["warnings"].as_array().into_iter().flatten()) {
                    eprintln!("warning: {}", warning.as_str().unwrap_or_default());
                }
                say!("{}", json!({"read": read, "written": written}));
                return Ok(());
            }
            let format = match args.number("--bits")? {
                None => WavFormat::default(),
                Some(bits) => WavFormat::from_bits(bits as u64).ok_or("--bits must be 16, 24 or 32")?,
            };
            let ext = std::path::Path::new(input).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
            let audio = decode(std::fs::read(input).map_err(|e| format!("{input}: {e}"))?, ext.as_deref()).map_err(|e| format!("{input}: {e}"))?;
            std::fs::write(output, encode_wav(&audio, format)).map_err(|e| format!("{output}: {e}"))?;
            say!("{}", json!({"path": output, "sample_rate": audio.sample_rate, "channels": audio.channels.len(), "frames": audio.frames()}));
        }
        "mcp" => {
            let args = Args::parse(argv, &["--bridge", TOKEN, TOKEN_FILE])?;
            let mut backend: Box<dyn Backend> = match args.number("--bridge")? {
                Some(port) => Box::new(
                    Bridge::connect(port as u16, &bridge_token(&args)?)
                        .map_err(|e| format!("cannot reach the app on port {port}: {e} (start it with `loopcraft --control {port}`)"))?,
                ),
                None => Box::new(Headless(open(&args)?)),
            };
            serve(backend.as_mut(), BufReader::new(std::io::stdin()), std::io::stdout()).map_err(|e| e.to_string())?;
        }
        "control" => {
            let args = Args::parse(argv, &[TOKEN, TOKEN_FILE])?;
            let [port, method, rest @ ..] = &args.positional[..] else { return Err("control needs <port> <method> [json params]".into()) };
            let port: u16 = port.parse().map_err(|_| format!("'{port}' is not a port"))?;
            let params = rest.first().map_or(Ok(json!({})), |p| serde_json::from_str(p).map_err(|e| format!("parameters are not JSON: {e}")))?;
            let result =
                Bridge::connect(port, &bridge_token(&args)?).map_err(|e| format!("cannot reach the app on port {port}: {e}"))?.call(method, &params)?;
            say!("{result}");
        }
        "" | "help" | "-h" | "--help" => say!("{}", USAGE.trim_end()),
        "-V" | "--version" => say!("loopcraft-cli {}", env!("CARGO_PKG_VERSION")),
        other => return Err(format!("unknown subcommand '{other}'\n\n{USAGE}")),
    }
    Ok(())
}

fn main() {
    if let Err(e) = run(std::env::args().skip(1)) {
        // A closed stdout (piping into `head`) is not worth a second error.
        let _ = writeln!(std::io::stderr(), "loopcraft-cli: {e}");
        std::process::exit(1);
    }
}
