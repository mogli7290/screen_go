mod probe;
mod server;
mod uinput;
mod web;
mod ws;

use screen_proto::DEFAULT_PORT;
use server::ServerConfig;
use web::WebConfig;

fn print_usage() {
    println!("screen_host - low-latency Fedora Wayland display host");
    println!("Usage:");
    println!("  screen_host probe");
    println!("  screen_host serve [--bind ADDR] [--width W] [--height H] [--fps N] [--uinput] [--max-frames N]");
    println!("  screen_host web   [--bind ADDR] [--capture wlr|mirror|grim|extend|test] [--codec h264|jpeg] [--width W] [--height H] [--fps N] [--quality Q] [--output NAME] [--uinput]");
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        print_usage();
        return;
    };

    match cmd.as_str() {
        "probe" => probe::run_probe(),
        "serve" => {
            let mut cfg = ServerConfig {
                bind: format!("127.0.0.1:{DEFAULT_PORT}"),
                width: 1280,
                height: 800,
                fps: 60,
                enable_uinput: false,
                max_frames: None,
            };

            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--bind" => cfg.bind = args.next().expect("missing value for --bind"),
                    "--width" => {
                        cfg.width = args
                            .next()
                            .expect("missing value for --width")
                            .parse()
                            .expect("invalid --width");
                    }
                    "--height" => {
                        cfg.height = args
                            .next()
                            .expect("missing value for --height")
                            .parse()
                            .expect("invalid --height");
                    }
                    "--fps" => {
                        cfg.fps = args
                            .next()
                            .expect("missing value for --fps")
                            .parse()
                            .expect("invalid --fps");
                    }
                    "--uinput" => cfg.enable_uinput = true,
                    "--max-frames" => {
                        cfg.max_frames = Some(
                            args.next()
                                .expect("missing value for --max-frames")
                                .parse()
                                .expect("invalid --max-frames"),
                        );
                    }
                    other => {
                        eprintln!("unknown argument: {other}");
                        print_usage();
                        std::process::exit(2);
                    }
                }
            }

            if let Err(e) = server::run_server(cfg) {
                eprintln!("server error: {e}");
                std::process::exit(1);
            }
        }
        "web" => {
            let mut cfg = WebConfig {
                bind: format!("127.0.0.1:{DEFAULT_PORT}"),
                width: 1280,
                height: 800,
                fps: 60,
                quality: 60,
                codec: "h264".to_string(),
                capture_mode: "mirror".to_string(),
                output: None,
                enable_uinput: false,
            };

            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--bind" => cfg.bind = args.next().expect("missing value for --bind"),
                    "--capture" => {
                        cfg.capture_mode = args.next().expect("missing value for --capture");
                    }
                    "--codec" => {
                        cfg.codec = args.next().expect("missing value for --codec");
                    }
                    "--width" => {
                        cfg.width = args
                            .next()
                            .expect("missing value for --width")
                            .parse()
                            .expect("invalid --width");
                    }
                    "--height" => {
                        cfg.height = args
                            .next()
                            .expect("missing value for --height")
                            .parse()
                            .expect("invalid --height");
                    }
                    "--fps" => {
                        cfg.fps = args
                            .next()
                            .expect("missing value for --fps")
                            .parse()
                            .expect("invalid --fps");
                    }
                    "--quality" => {
                        cfg.quality = args
                            .next()
                            .expect("missing value for --quality")
                            .parse()
                            .expect("invalid --quality");
                    }
                    "--output" => {
                        cfg.output = Some(args.next().expect("missing value for --output"));
                    }
                    "--uinput" => cfg.enable_uinput = true,
                    other => {
                        eprintln!("unknown argument: {other}");
                        print_usage();
                        std::process::exit(2);
                    }
                }
            }

            if let Err(e) = web::run_web(cfg) {
                eprintln!("web server error: {e}");
                std::process::exit(1);
            }
        }
        "-h" | "--help" => print_usage(),
        other => {
            eprintln!("unknown command: {other}");
            print_usage();
            std::process::exit(2);
        }
    }
}
