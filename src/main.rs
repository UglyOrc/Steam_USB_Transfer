#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adapter;
mod app;
mod flow;
mod lang;
mod node;
mod os;
mod steam;
mod theme;
mod transfer;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--elevated") {
        std::process::exit(os::elevated_main(&args[1..]));
    }

    let config = node::Config::load();
    lang::set(config.english);
    let node = node::Node::new(config);
    node.start();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([820.0, 640.0])
            .with_min_inner_size([480.0, 400.0])
            // Ikon jendela dan taskbar; ikon berkas exe ditanam oleh build.rs.
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("ikon tertanam")),
        ..Default::default()
    };
    eframe::run_native("Steam USB-C", options, Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, node, app::Actions::default())))))
}
