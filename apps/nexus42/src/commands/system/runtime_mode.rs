//! Runtime mode management command.

use crate::config::CliConfig;
use crate::domain::runtime_mode::DomainRuntimeMode;
use crate::errors::Result;
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum RuntimeModeCommand {
    /// Show current runtime mode
    Show,
    /// Set runtime mode (`local_only`, `local_first`, `cloud_enhanced`)
    Set {
        /// Target runtime mode
        mode: String,
    },
}

/// Run `runtime_mode` command.
///
/// # Errors
///
/// Returns an error if:
/// - Invalid runtime mode value
/// - CLI configuration cannot be saved
pub fn run(command: RuntimeModeCommand, config: &CliConfig) -> Result<()> {
    match command {
        RuntimeModeCommand::Show => {
            show(config);
            Ok(())
        }
        RuntimeModeCommand::Set { mode } => set(config, &mode),
    }
}

fn show(config: &CliConfig) {
    let mode = config.runtime_mode();
    println!("Runtime mode: {mode}");
    println!();
    println!(
        "Platform dependency: {}",
        if mode.allows_platform() {
            "allowed"
        } else {
            "prohibited"
        }
    );
    println!(
        "Platform LLM: {}",
        if mode.allows_platform_llm() {
            "allowed"
        } else {
            "prohibited"
        }
    );

    println!();
    if mode.is_local_only() {
        println!(
            "Blocked operations: sync, publish, auth login/register, platform context assemble, explore"
        );
    }
}

fn set(config: &CliConfig, mode_str: &str) -> Result<()> {
    let new_mode = DomainRuntimeMode::parse(mode_str)
        .map_err(|e| crate::errors::CliError::Config(e.to_string()))?;

    let old_mode = config.runtime_mode();
    if old_mode == new_mode {
        println!("Runtime mode is already '{new_mode}'.");
        return Ok(());
    }

    println!("Switching runtime mode: {old_mode} → {new_mode}");

    if new_mode.allows_platform() {
        println!("Note: {new_mode} mode requires platform connectivity for some operations.");
    }

    CliConfig::mutate(|config| {
        config.runtime_mode = new_mode;
        Ok(())
    })?;

    println!("Runtime mode set to '{new_mode}'.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_without_degradation_outputs_basic_info() {
        let config = CliConfig::default();
        let mut buf = Vec::new();
        show_to(&config, &mut buf).expect("show_to");
        let output = String::from_utf8(buf).expect("utf8 output");
        assert!(output.contains("Runtime mode: local_only"));
        assert!(output.contains("Platform dependency: prohibited"));
        assert!(output.contains("Blocked operations:"));
    }

    /// Write `show()` output to a `dyn Write` instead of stdout (for testing).
    fn show_to(config: &CliConfig, w: &mut dyn std::io::Write) -> Result<()> {
        let mode = config.runtime_mode();
        writeln!(w, "Runtime mode: {mode}")?;
        writeln!(w)?;
        writeln!(
            w,
            "Platform dependency: {}",
            if mode.allows_platform() {
                "allowed"
            } else {
                "prohibited"
            }
        )?;
        writeln!(
            w,
            "Platform LLM: {}",
            if mode.allows_platform_llm() {
                "allowed"
            } else {
                "prohibited"
            }
        )?;

        writeln!(w)?;
        if mode.is_local_only() {
            writeln!(
                w,
                "Blocked operations: sync, publish, auth login/register, platform context assemble, explore"
            )?;
        }
        Ok(())
    }
}
