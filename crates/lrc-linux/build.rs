//! 注入 git commit / 构建时间（共享实现见仓库根 build-support/build-info.rs）。
include!("../../build-support/build-info.rs");

fn main() {
    emit_build_info();
}
