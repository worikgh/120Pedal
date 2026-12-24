//! `lv2-sets` — offline tool for 120Pedal's board/switch files.
//!
//! ```text
//! lv2-sets check  [--pedals-dir DIR]                 validate boards/ and switches.json
//! lv2-sets emit   [--pedals-dir DIR] [-o FILE]       print Initialise / pedal_N / .names
//! lv2-sets write  [--pedals-dir DIR]                 write those files (start-up generator)
//! lv2-sets import <board.ttl> [--name NAME] [--slot N] [--pedals-dir DIR]
//!                                                     import a mod-ui / ingen board
//! lv2-sets emit-pedal-cfg [--pedals-dir DIR]         print the pedal.cfg for every switch
//! ```

use clap::{Parser, Subcommand};
use pedal_state as ps;
use std::fs;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
#[command(version, about = "Validate and generate 120Pedal pedalboard / switch files")]
struct Cli {
    /// Directory holding boards/, switches.json, .state (default: $QZN3T_PEDALS_DIR or ./PEDALS)
    #[arg(long, global = true)]
    pedals_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Validate boards/ and switches.json (exit 1 with the reasons when bad)
    Check,
    /// Print the generated Initialise, pedal_<N> and .names files
    Emit {
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Write Initialise, pedal_<N> and .names into the pedals directory
    Write,
    /// Import a mod-ui / ingen .ttl pedalboard as a board; optionally assign
    /// it to a switch slot
    Import {
        ttl: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        slot: Option<u8>,
        /// Print warnings on stderr (the count is always reported)
        #[arg(long)]
        verbose: bool,
    },
    /// Print a pedal.cfg with one LV2 switch per slot in switches.json
    EmitPedalCfg,
    /// List the installed LV2 plugins (URI<TAB>name<TAB>class)
    Ls,
}

fn pedals_dir(cli: &Cli) -> PathBuf {
    if let Some(d) = &cli.pedals_dir {
        return d.clone();
    }
    if let Some(d) = std::env::var_os("QZN3T_PEDALS_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from("PEDALS")
}

fn main() {
    let cli = Cli::parse();
    let dir = pedals_dir(&cli);
    let code = match &cli.command {
        Command::Check => check(&dir),
        Command::Emit { output } => emit(&dir, output.as_deref(), false),
        Command::Write => emit(&dir, None, true),
        Command::Import {
            ttl,
            name,
            slot,
            verbose,
        } => import(&dir, ttl, name.as_deref(), *slot, *verbose),
        Command::EmitPedalCfg => emit_pedal_cfg(&dir),
        Command::Ls => ls(),
    };
    std::process::exit(code);
}

fn check(dir: &Path) -> i32 {
    let boards = match ps::load_boards(dir) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let _pedal_slots = ps::pedal_slots_for(dir);
    match ps::load_assignment(dir) {
        Ok(a) => {
            println!(
                "ok: {} board(s), {} switch slot(s) ({} assigned)",
                boards.len(),
                a.slots.len(),
                a.slots.iter().filter(|s| s.board.is_some()).count()
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn emit(dir: &Path, output: Option<&Path>, write: bool) -> i32 {
    let boards = match ps::load_boards(dir) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let assignment = match ps::load_assignment(dir) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if write {
        match ps::write_generated_files(&assignment, &boards, dir) {
            Ok(g) => {
                println!(
                    "wrote {}/Initialise, {} pedal_<N> file(s), .names",
                    dir.display(),
                    g.activations.len()
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        }
    } else {
        let files = ps::emit_files(&assignment, &boards);
        let text = ps::format_files(&files);
        match output {
            Some(path) => {
                if let Err(e) = fs::write(path, text) {
                    eprintln!("cannot write {}: {e}", path.display());
                    return 1;
                }
            }
            None => print!("{text}"),
        }
        0
    }
}

fn import(dir: &Path, ttl: &Path, name: Option<&str>, slot: Option<u8>, verbose: bool) -> i32 {
    let text = match fs::read_to_string(ttl) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", ttl.display());
            return 1;
        }
    };
    let fallback = name.map(str::to_string).unwrap_or_else(|| {
        ttl.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported")
            .trim_end_matches(".pedalboard")
            .to_string()
    });
    let mut imported = ps::import_ttl(&text, &fallback);
    if let Some(n) = name {
        imported.board.name = n.to_string();
    }
    if !imported.warnings.is_empty() {
        eprintln!("built with {} warning(s):", imported.warnings.len());
        if verbose {
            for w in &imported.warnings {
                eprintln!("  - {w}");
            }
        }
    }
    // Avoid clobbering an existing board with a different one of the same name
    let existing = ps::load_boards(dir).unwrap_or_default();
    if existing.iter().any(|b| b.name == imported.board.name) {
        imported.board.name = unique_name(&existing, &imported.board.name);
        eprintln!("board with that name exists; imported as {:?}", imported.board.name);
    }
    if let Err(e) = ps::save_board(&imported.board, dir) {
        eprintln!("{e}");
        return 1;
    }
    if let Some(slot) = slot {
        let mut assignment = match ps::load_assignment(dir) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        if let Some(s) = assignment.slots.iter_mut().find(|s| s.slot == slot) {
            s.board = Some(imported.board.name.clone());
            if let Err(e) = ps::save_assignment(&assignment, dir) {
                eprintln!("{e}");
                return 1;
            }
        } else {
            eprintln!("no switch slot {slot} in switches.json");
        }
    }
    println!(
        "imported {:?}: {} plugin(s), {} warning(s)",
        imported.board.name,
        imported.board.plugins.len(),
        imported.warnings.len()
    );
    0
}

fn unique_name(boards: &[ps::Board], name: &str) -> String {
    for n in 2..1000 {
        let c = format!("{name} {n}");
        if !boards.iter().any(|b| b.name == c) {
            return c;
        }
    }
    name.to_string()
}

fn emit_pedal_cfg(dir: &Path) -> i32 {
    let assignment = match ps::load_assignment(dir) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut out = String::new();
    for s in &assignment.slots {
        match &s.board {
            Some(_) => {
                let _ = writeln!(out, "j LV2 {} pedal_{}", s.slot, s.slot);
            }
            None => {
                // An empty switch still needs an entry so jack_midi knows the
                // slot exists; point it at an empty pedal_<N> file
                let _ = writeln!(out, "j LV2 {} pedal_{}", s.slot, s.slot);
            }
        }
    }
    print!("{out}");
    0
}

fn ls() -> i32 {
    let exe = std::env::current_exe().ok();
    let helper = exe
        .as_ref()
        .and_then(|e| e.parent())
        .map(|d| d.join("lv2-catalogue"));
    let Some(helper) = helper.filter(|h| h.is_file()) else {
        eprintln!("lv2-catalogue helper not found");
        return 1;
    };
    match std::process::Command::new(helper).output() {
        Ok(out) if out.status.success() => {
            #[derive(serde::Deserialize)]
            struct P {
                uri: String,
                name: String,
                class: String,
                #[serde(default)]
                audio_in: u32,
                #[serde(default)]
                audio_out: u32,
            }
            #[derive(serde::Deserialize)]
            struct C {
                plugins: Vec<P>,
            }
            let text = String::from_utf8_lossy(&out.stdout);
            match serde_json::from_str::<C>(&text) {
                Ok(c) => {
                    for p in c.plugins {
                        println!("{}\t{}\t{}\t{}→{}", p.uri, p.name, p.class, p.audio_in, p.audio_out);
                    }
                    0
                }
                Err(e) => {
                    eprintln!("bad catalogue JSON: {e}");
                    1
                }
            }
        }
        Ok(out) => {
            eprintln!("{}", String::from_utf8_lossy(&out.stderr));
            1
        }
        Err(e) => {
            eprintln!("cannot run helper: {e}");
            1
        }
    }
}
