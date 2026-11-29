// SPDX-License-Identifier: GPL-3.0-only

#[path = "src/shares.rs"]
pub mod shares;

use std::error::Error;
use std::fmt;
use std::process::ExitCode;

use ftlproxy_out_dir::{NextStep, OutDir, OutFileUnwritten, finish_build_script};
use quote::{ToTokens, quote};
use shares::{GuestShares, Share};

const SHARES_FILE: &str = "crates/ftlproxy-guest-shares/shares.toml";

fn main() -> ExitCode {
    finish_build_script(write_shares())
}

fn write_shares() -> Result<(), SharesUnwritten> {
    println!("cargo::rerun-if-changed=shares.toml");
    let shares: GuestShares<String> =
        toml::from_str(include_str!("shares.toml")).map_err(SharesUnwritten::Parse)?;
    refuse_shared_tag_or_mount_point(&shares)?;
    let _included_by_lib = OutDir::of_build_script()?.write(
        "shares.rs",
        shares_expression(&shares).to_token_stream().to_string(),
    )?;
    Ok(())
}

fn refuse_shared_tag_or_mount_point(
    GuestShares { input, output, .. }: &GuestShares<String>,
) -> Result<(), SharesUnwritten> {
    if input.tag == output.tag {
        return Err(SharesUnwritten::TagShared {
            tag: input.tag.clone(),
        });
    }
    if input.mount_point == output.mount_point {
        return Err(SharesUnwritten::MountPointShared {
            mount_point: input.mount_point.clone(),
        });
    }
    Ok(())
}

fn shares_expression(
    GuestShares {
        store_disk,
        input,
        output,
    }: &GuestShares<String>,
) -> impl ToTokens {
    let (input, output) = (share_expression(input), share_expression(output));
    quote! { GuestShares { store_disk: #store_disk, input: #input, output: #output } }
}

fn share_expression(Share { tag, mount_point }: &Share<String>) -> impl ToTokens {
    quote! { Share { tag: #tag, mount_point: #mount_point } }
}

#[derive(Debug)]
enum SharesUnwritten {
    Parse(toml::de::Error),
    TagShared { tag: String },
    MountPointShared { mount_point: String },
    OutFile(OutFileUnwritten),
}

impl fmt::Display for SharesUnwritten {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SharesUnwritten::Parse(_) => write!(f, "{SHARES_FILE} does not describe the shares"),
            SharesUnwritten::TagShared { tag } => {
                write!(f, "both shares in {SHARES_FILE} have the tag {tag:?}")
            }
            SharesUnwritten::MountPointShared { mount_point } => write!(
                f,
                "both shares in {SHARES_FILE} have the mount point {mount_point:?}"
            ),
            SharesUnwritten::OutFile(error) => error.fmt(f),
        }
    }
}

impl Error for SharesUnwritten {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SharesUnwritten::Parse(source) => Some(source),
            SharesUnwritten::TagShared { .. } | SharesUnwritten::MountPointShared { .. } => None,
            SharesUnwritten::OutFile(error) => error.source(),
        }
    }
}

impl NextStep for SharesUnwritten {
    fn next_step(&self) -> &'static str {
        match self {
            SharesUnwritten::Parse(_) => {
                "correct the file where the parser error before this points, so that it gives \
                 store_disk, and tag and mount_point under both [input] and [output], and no \
                 other key"
            }
            SharesUnwritten::TagShared { .. } => {
                "give [input] and [output] a tag each of their own"
            }
            SharesUnwritten::MountPointShared { .. } => {
                "give [input] and [output] a mount point each of their own"
            }
            SharesUnwritten::OutFile(error) => error.next_step(),
        }
    }
}

impl From<OutFileUnwritten> for SharesUnwritten {
    fn from(error: OutFileUnwritten) -> Self {
        SharesUnwritten::OutFile(error)
    }
}
