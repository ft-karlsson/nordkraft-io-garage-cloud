//! `nordkraft expose` on the terminal.

use colored::*;
use dialoguer::{theme::ColorfulTheme, Confirm};
use serde_json::Value;

use crate::core::aliases::resolve_alias;
use crate::core::expose::{self, AllowChange, ExposeRequest, Outcome};
use crate::ExposeCommands;

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn who(e: &Value) -> String {
    if e.get("public").and_then(|p| p.as_bool()) == Some(true) {
        "EVERY address (public)".red().bold().to_string()
    } else {
        e.get("allow")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    }
}

fn status_colored(status: &str) -> ColoredString {
    match status {
        "active" => "open".green(),
        "disabled" => "closed (container not running)".yellow(),
        "pending" => "opening".yellow(),
        "removing" => "closing".yellow(),
        "error" => "error (retrying)".red(),
        other => other.normal(),
    }
}

fn print_exposure(e: &Value) {
    println!(
        "   {} {}",
        "Address:".cyan(),
        text(e, "address").white().bold()
    );
    println!(
        "   {} {}:{}",
        "Target: ".cyan(),
        text(e, "container"),
        e.get("target_port").and_then(|p| p.as_u64()).unwrap_or(0)
    );
    println!(
        "   {} {}",
        "Status: ".cyan(),
        status_colored(text(e, "status"))
    );
    println!("   {} {}", "Allowed:".cyan(), who(e));
    if text(e, "mode") == "sni" {
        println!(
            "   {} TLS passthrough, routed by hostname (SNI). Your container holds the certificate.",
            "TLS:    ".cyan()
        );
    } else {
        println!(
            "   {} none added — bytes are forwarded as they are. Use TLS in your service.",
            "TLS:    ".cyan()
        );
    }
    if let Some(exp) = e.get("expires_at").and_then(|x| x.as_str()) {
        println!("   {} {}", "Expires:".cyan(), exp);
    }
    if let Some(err) = e.get("last_error").and_then(|x| x.as_str()) {
        println!("   {} {}", "Error:  ".red(), err);
    }
}

/// Show the warnings and ask. In a non-interactive run without -y nothing is
/// assumed: opening a port wider than asked is never a default.
fn confirm_warnings(warnings: &[String], yes: bool) -> Result<bool, Box<dyn std::error::Error>> {
    // Warnings go to stderr so `--json -y` leaves a clean JSON document on stdout.
    eprintln!();
    for w in warnings {
        eprintln!("   {} {}", "⚠".yellow().bold(), w.yellow());
    }
    eprintln!();
    if yes {
        return Ok(true);
    }
    if crate::non_interactive() {
        return Err(
            "This needs a confirmation. Read the warnings above and repeat with -y.".into(),
        );
    }
    Ok(Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt("Open it anyway?")
        .default(false)
        .interact()?)
}

pub(crate) async fn handle_expose(
    command: ExposeCommands,
    json_output: bool,
    yes: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        ExposeCommands::Add {
            container,
            port,
            allow,
            public,
            sni,
            name,
            hostname,
            ttl,
            dry_run,
        } => {
            if !public && allow.is_empty() {
                return Err("Say who may connect: --allow <address or CIDR>[,…]\n   \
                     (your own public address: curl -4 ifconfig.me)\n   \
                     To open the port to every address on the internet, say so with --public."
                    .into());
            }
            let ttl_seconds = match ttl.as_deref() {
                Some(t) => Some(expose::parse_ttl(t)?),
                None => None,
            };
            let mut req = ExposeRequest {
                container: resolve_alias(&container),
                port,
                allow,
                public,
                sni,
                name,
                hostname,
                ttl_seconds,
                confirm: false,
                dry_run,
            };
            if !json_output {
                println!(
                    "{}",
                    format!("🔌 Opening a public port for {}:{}...", req.container, port).cyan()
                );
            }

            let result = match expose::add(&req).await? {
                Outcome::Done(v) => v,
                Outcome::NeedsConfirmation(warnings) => {
                    if json_output && !yes {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "needs_confirmation": true,
                                "warnings": warnings,
                                "hint": "repeat with -y to accept"
                            }))?
                        );
                        return Err("confirmation required".into());
                    }
                    if !confirm_warnings(&warnings, yes)? {
                        println!("Nothing was opened.");
                        return Ok(());
                    }
                    req.confirm = true;
                    match expose::add(&req).await? {
                        Outcome::Done(v) => v,
                        Outcome::NeedsConfirmation(_) => {
                            return Err("The controller asked for confirmation twice".into())
                        }
                    }
                }
            };

            if json_output {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            if result.get("dry_run").is_some() {
                println!("{}", "Dry run — nothing was opened:".yellow().bold());
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Some(e) = result.get("exposure") else {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            };
            if text(&result, "status") == "reserved" {
                println!("{}", "✅ Address reserved".green().bold());
            } else {
                println!("{}", "✅ Port is open".green().bold());
            }
            println!();
            print_exposure(e);
            if let Some(note) = result.get("note").and_then(|n| n.as_str()) {
                println!();
                println!("   {}", note.dimmed());
            }
            if result.get("simulated").and_then(|s| s.as_bool()) == Some(true) {
                println!();
                println!(
                    "   {}",
                    "Dev mode: the edge is simulated, nothing is reachable from outside.".yellow()
                );
            }
            println!();
            println!(
                "   {}",
                "Your container sees connections coming from the platform's edge, not from the client's address."
                    .dimmed()
            );
            println!(
                "   Change who may connect: {}",
                format!("nordkraft expose allow {} --add <address>", container)
                    .white()
                    .bold()
            );
        }

        ExposeCommands::List { container } => {
            let result = expose::list(container.as_deref()).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let rows = result
                .get("exposures")
                .and_then(|e| e.as_array())
                .cloned()
                .unwrap_or_default();
            if rows.is_empty() {
                println!("{}", "No public ports. Everything is private.".green());
            } else {
                println!("{}", "🔌 Public ports:".cyan().bold());
                println!();
                for e in &rows {
                    println!(
                        "   {}  →  {}:{}   {}",
                        text(e, "address").white().bold(),
                        text(e, "container"),
                        e.get("target_port").and_then(|p| p.as_u64()).unwrap_or(0),
                        status_colored(text(e, "status"))
                    );
                    println!("      {} {}", "allowed:".dimmed(), who(e));
                    if let Some(exp) = e.get("expires_at").and_then(|x| x.as_str()) {
                        println!("      {} {}", "expires:".dimmed(), exp);
                    }
                }
            }
            println!();
            println!(
                "   {} of {} used",
                result.get("used").and_then(|u| u.as_i64()).unwrap_or(0),
                result.get("limit").and_then(|u| u.as_i64()).unwrap_or(0)
            );
        }

        ExposeCommands::Show { container } => {
            let result = expose::list(Some(&container)).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let rows = result
                .get("exposures")
                .and_then(|e| e.as_array())
                .cloned()
                .unwrap_or_default();
            if rows.is_empty() {
                println!("{} has no public ports.", resolve_alias(&container));
                return Ok(());
            }
            for e in &rows {
                print_exposure(e);
                println!("   {}", text(e, "explanation").dimmed());
                println!();
            }
        }

        ExposeCommands::Allow {
            container,
            port,
            add,
            rm,
            set,
            public,
        } => {
            let port = match port {
                Some(p) => p,
                None => expose::only_port(&container).await?,
            };
            let mut change = AllowChange {
                add,
                remove: rm,
                set: if set.is_empty() { None } else { Some(set) },
                public: public.then_some(true),
                confirm: false,
            };
            let result = match expose::allow(&container, port, &change).await? {
                Outcome::Done(v) => v,
                Outcome::NeedsConfirmation(warnings) => {
                    if json_output && !yes {
                        return Err("confirmation required: repeat with -y to accept".into());
                    }
                    if !confirm_warnings(&warnings, yes)? {
                        println!("Nothing was changed.");
                        return Ok(());
                    }
                    change.confirm = true;
                    match expose::allow(&container, port, &change).await? {
                        Outcome::Done(v) => v,
                        Outcome::NeedsConfirmation(_) => {
                            return Err("The controller asked for confirmation twice".into())
                        }
                    }
                }
            };
            if json_output {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            if text(&result, "status") == "unchanged" {
                println!("{}", "Nothing to change.".yellow());
            } else {
                println!("{}", "✅ Updated".green().bold());
            }
            if let Some(e) = result.get("exposure") {
                println!();
                print_exposure(e);
            }
        }

        ExposeCommands::Rm { container, port } => {
            let result = expose::remove(&container, port).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            println!("{}", "✅ Closed".green().bold());
            for a in result
                .get("closed")
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
            {
                println!("   {}", a.as_str().unwrap_or(""));
            }
        }
    }
    Ok(())
}
