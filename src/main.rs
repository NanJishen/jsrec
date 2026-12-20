#![windows_subsystem = "windows"]

mod audio;
mod config;
mod effects;
mod geom;
mod recorder;
mod ui;

fn main() {
    ui::run();
}
