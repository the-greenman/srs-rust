mod commands;
mod input;
mod output;
pub mod payload;

use clap::Parser;
use commands::Cli;
use output::OutputDTO;
use std::io::IsTerminal;
use std::process;

fn main() {
    let cli = Cli::parse();
    let format = cli.format;
    let pretty = cli.pretty || std::io::stdout().is_terminal();

    match commands::dispatch(cli) {
        Ok(result) => {
            // result is already a rendered string from the command handler
            // For now, handlers use output::ok/err which render compact JSON
            // In the future, handlers will return OutputDTO and render here
            // Parse the JSON result and re-render in the requested format; `render_text`
            // answers for the commands with a text form and says "planned" for the rest.
            let dto: OutputDTO = serde_json::from_str(&result)
                .unwrap_or_else(|_| OutputDTO::err("srs", vec![result]));
            println!("{}", dto.render(format, pretty));
            process::exit(0);
        }
        Err(e) => {
            // `{:#}` renders the whole chain. Handlers add context ("Failed to
            // open .srsj session at …"); the diagnostic that actually explains
            // the failure is the source underneath it.
            let dto = OutputDTO::from_anyhow("srs", &e);
            println!("{}", dto.render(format, pretty));
            process::exit(1);
        }
    }
}
