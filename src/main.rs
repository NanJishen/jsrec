#![windows_subsystem = "windows"]

mod annotate;
mod audio;
mod config;
mod effects;
mod geom;
mod ico;
mod keys;
mod recorder;
mod ui;

fn main() {
    ui::run();
}
