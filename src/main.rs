#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adapter;
mod app;
mod flow;
mod node;
mod setup;
mod steam;
mod theme;
mod transfer;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--elevated") {
        std::process::exit(setup::elevated_main(&args[1..]));
    }

    let node = node::Node::new(node::Config::load());
    node.start();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([820.0, 640.0])
            .with_min_inner_size([480.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native("Steam USB-C", options, Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, node, app::Actions::default())))))
}
