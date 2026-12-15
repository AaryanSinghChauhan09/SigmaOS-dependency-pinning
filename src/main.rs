#![forbid(unsafe_code)]
//! SigmaOS-dependency-pinning — apt pinning CLI.
//!
//! Commands:
//!   pin list [--all]         — managed pins (or all system pins)
//!   pin add <pkg> <pin> <prio>
//!   pin rm <line-no>
//!   pin policy <pkg>         — apt-cache policy for a package
//!   pin check <pkg>          — which pins match + effective policy
//!
//! Managed file: $SIGMAOS_PIN_CONF or /etc/apt/preferences.d/99-sigmaos-pin.

use std::path::PathBuf;
use std::process::ExitCode;

use dependency_pinning::{
    default_pin_path, load_all_pins, load_managed, package_policy, write_pins, Pin,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-dependency-pinning: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-dependency-pinning [--conf PATH] <command>\n\
         \n\
         commands:\n\
         \x20 list [--all]\n\
         \x20 add <pkg> <pin-expr> <priority>\n\
         \x20 rm <line-no>\n\
         \x20 policy <pkg>\n\
         \x20 check <pkg>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn store_path(args: &[String]) -> Result<(PathBuf, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_PIN_CONF")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_pin_path());
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--conf" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--conf requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((path, rest))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let (path, rest) = match store_path(&args) {
        Ok(v) => v,
        Err(c) => return c,
    };
    let Some((cmd, rest)) = rest.split_first() else {
        usage();
    };
    match cmd.as_str() {
        "list" => {
            if rest.iter().any(|a| a == "--all" || a == "-a") {
                match load_all_pins() {
                    Ok(all) => {
                        for (file, pin) in all {
                            println!(
                                "{:<50} {} -> {} (prio {})",
                                file.display(),
                                pin.package,
                                pin.pin,
                                pin.priority
                            );
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            } else {
                match load_managed(&path) {
                    Ok(pins) => {
                        for (i, p) in pins.iter().enumerate() {
                            println!(
                                "{:>3}  {:<30} {:<35} prio {}",
                                i + 1,
                                p.package,
                                p.pin,
                                p.priority
                            );
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            }
        }
        "add" => {
            if rest.len() < 3 {
                return fail("usage: add <pkg> <pin-expr> <priority>");
            }
            let pkg = &rest[0];
            // Pin expressions contain spaces ("release a=noble-security"),
            // so join all middle args.
            let pin_expr = rest[1..rest.len() - 1].join(" ");
            let prio = rest.last().unwrap();
            let Ok(priority) = prio.parse::<i32>() else {
                return fail("priority must be an integer");
            };
            let pin = Pin {
                package: pkg.clone(),
                pin: pin_expr,
                priority,
            };
            match load_managed(&path).and_then(|mut pins| {
                pins.push(pin.clone());
                write_pins(&path, &pins)
            }) {
                Ok(()) => {
                    println!("{}", pin.to_stanza());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "rm" => {
            let Some(n) = rest.first().and_then(|s| s.parse::<usize>().ok()) else {
                return fail("usage: rm <line-no>");
            };
            if n == 0 {
                return fail("line numbers start at 1");
            }
            match load_managed(&path).and_then(|mut pins| {
                if n > pins.len() {
                    return Err(format!("no pin {n} ({} pins)", pins.len()));
                }
                pins.remove(n - 1);
                write_pins(&path, &pins)
            }) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            }
        }
        "policy" => {
            let Some(pkg) = rest.first() else {
                return fail("usage: policy <pkg>");
            };
            match package_policy(pkg) {
                Ok(p) => {
                    if let Some(i) = &p.installed {
                        println!("Installed: {i}");
                    }
                    if let Some(c) = &p.candidate {
                        println!("Candidate: {c}");
                    }
                    for v in &p.versions {
                        println!("  {:>6}  {}", v.priority, v.version);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "check" => {
            let Some(pkg) = rest.first() else {
                return fail("usage: check <pkg>");
            };
            let all = load_all_pins().unwrap_or_default();
            let matching: Vec<&Pin> = all
                .iter()
                .filter(|(_, p)| p.matches(pkg))
                .map(|(_, p)| p)
                .collect();
            println!("# pins matching {pkg}: {}", matching.len());
            for p in &matching {
                println!("  {} -> {} (prio {})", p.package, p.pin, p.priority);
            }
            match package_policy(pkg) {
                Ok(pol) => {
                    if let Some(c) = &pol.candidate {
                        println!("candidate: {c}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
