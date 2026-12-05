use gem5rs::board::p6::{self, Serial};
use std::{
    fs,
    io::{self, Read},
    sync::mpsc,
    thread,
};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [config] => println!("{}", p6::run(&fs::read_to_string(config)?, None)?),
        [option, config, report] if option == "--stdio" => {
            let config = fs::read_to_string(config)?;
            let (sender, rx) = mpsc::sync_channel(1024);
            thread::spawn(move || {
                let input = io::stdin().lock();
                for byte in input.bytes() {
                    match byte {
                        Ok(byte) if sender.send(byte).is_ok() => (),
                        _ => break,
                    }
                }
            });
            let serial = Serial {
                rx,
                tx: Box::new(io::stdout()),
            };
            fs::write(report, p6::run(&config, Some(serial))?)?;
        }
        _ => {
            return Err(
                "usage: linux-boot CONFIG.json | linux-boot --stdio CONFIG.json REPORT.json".into(),
            );
        }
    }
    Ok(())
}
