//! The shared driver build (`../build-support/build.rs`), plus the WDK's own layout of the BRBs the
//! filter reads: bindings of the BRB structures of `bthddi.h`, generated into `OUT_DIR/bthddi.rs`
//! for the target being built. `brb.rs` checks its offsets and sizes against them at compile time,
//! so a WDK whose layout differs fails the build instead of being read wrong.

use std::path::PathBuf;

use wdk_build::{ApiSubset, BuilderExt as _, Config};

#[path = "../build-support/build.rs"]
mod driver;

/// The BRB structures and constants `brb.rs` checks.
const BRB_TYPES: &str = "_BRB_HEADER|_BRB_L2CA_OPEN_CHANNEL|_BRB_L2CA_OPEN_ENHANCED_CHANNEL|_BRB_L2CA_CLOSE_CHANNEL|_BRB_L2CA_ACL_TRANSFER|_BRB_TYPE";
/// The constants of `bthdef.h` that `brb.rs` checks.
const BRB_VARS: &str = "PSM_HID_INTERRUPT|ACL_TRANSFER_DIRECTION_IN";

fn main() -> Result<(), Box<dyn core::error::Error>> {
    driver::main()?;
    let config = Config::from_env_auto()?;
    let mut headers = config.bindgen_header_contents([ApiSubset::Base])?;
    headers.push_str("#include \"bthdef.h\"\n#include \"bthddi.h\"\n");
    let bindings = bindgen::Builder::wdk_default(&config)?
        .header_contents("bthddi-input.h", &headers)
        .allowlist_type(BRB_TYPES)
        .allowlist_var(BRB_VARS)
        .generate()?;
    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    bindings.write_to_file(out_dir.join("bthddi.rs"))?;
    Ok(())
}
