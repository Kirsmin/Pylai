// ManagePylai 运维工具（Rust 版）。入口仅做模块组装，逻辑全部分布在子模块。
mod cli;
mod compose;
mod core;
mod daemon;
mod editor;
mod install;
mod mpi;
mod release;
mod services;
mod tui;

fn main() {
    std::process::exit(cli::run());
}
