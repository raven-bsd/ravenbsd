// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Release copies of diagnostic fixtures obey the same dynamic policy as applications.
//! Standalone synthetic fixture build scripts keep their original static contract.

use std::{fs, path::Path};

use anyhow::{Context, Result, bail};

use crate::build::{self, Arch};
use crate::process::{CommandSpec, run};
use crate::profiles::Profile;

const C_FIXTURES: [(&str, &str, &str); 5] = [
    ("pty-path", "pty-path.c", "pty-path"),
    ("pty-path", "exec.c", "exec"),
    ("ssh-openpty", "openpty.c", "openpty-null"),
    ("tmp-writable", "tmp_writable.c", "tmp-writable"),
    ("kill-term", "kill_term.c", "kill-term"),
];

fn requested(profile: &Profile, fixture: &str, binary: &str) -> bool {
    profile.initfs.dynamic
        && profile
            .initfs
            .files
            .iter()
            .any(|file| file.src == format!("build/fixtures/{fixture}/{{arch}}/{binary}"))
}

pub(crate) fn build(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    for (fixture, source, binary) in C_FIXTURES {
        if !requested(profile, fixture, binary) {
            continue;
        }
        let out = root.join(format!("build/fixtures/{fixture}/{}", arch.as_str()));
        fs::create_dir_all(&out)?;
        let runtime = root.join("build").join(arch.as_str());
        let sysroot = runtime.join("sysroot");
        let object = out.join(format!("{binary}-dynamic.o"));
        let target = format!("{}-unknown-ravenbsd", arch.as_str());
        let compiler = std::env::var("CC").unwrap_or_else(|_| "clang".into());
        let mut args = vec![
            format!("--target={target}"),
            format!("--sysroot={}", sysroot.display()),
            "-std=gnu11".into(),
            "-O1".into(),
            "-fPIE".into(),
            "-D__ravenbsd__=1".into(),
            "-D__unix__=1".into(),
            "-Werror=implicit-function-declaration".into(),
            "-c".into(),
            root.join(format!("tests/fixtures/{fixture}/{source}"))
                .display()
                .to_string(),
            "-o".into(),
            object.display().to_string(),
        ];
        if arch == Arch::Aarch64 {
            args.push("-mgeneral-regs-only".into());
        } else {
            args.extend(["-mno-sse".into(), "-mno-mmx".into(), "-msoft-float".into()]);
        }
        if run(&CommandSpec::new(&compiler, args, root))? != 0 {
            bail!("dynamic release fixture {fixture}/{binary}: compilation failed");
        }
        let mut args = vec![
            format!("--target={target}"),
            format!("--sysroot={}", sysroot.display()),
            "-fuse-ld=lld".into(),
            "-nostdlib".into(),
            "-nostartfiles".into(),
            "-pie".into(),
            "-Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1".into(),
            "-Wl,--image-base=0x400000,-z,max-page-size=4096,-z,common-page-size=4096".into(),
            runtime.join("Scrt1.o").display().to_string(),
            runtime.join("crti.o").display().to_string(),
            object.display().to_string(),
            format!("-L{}", sysroot.join("lib").display()),
            format!("-L{}", sysroot.join("usr/lib").display()),
            "-lc".into(),
        ];
        let builtins = sysroot.join("usr/lib/libclang_rt.builtins.a");
        if arch == Arch::Aarch64 {
            args.push("-Wl,-m,aarch64linux".into());
        }
        if builtins.is_file() {
            args.push(builtins.display().to_string());
        }
        args.extend([
            runtime.join("crtn.o").display().to_string(),
            "-o".into(),
            out.join(binary).display().to_string(),
        ]);
        if run(&CommandSpec::new(&compiler, args, root))? != 0 {
            bail!("dynamic release fixture {fixture}/{binary}: link failed");
        }
    }
    if requested(profile, "postchild-std", "postchild-std") {
        let target = crate::brush::target_for(arch);
        let directory = root.join(format!(
            "build/cargo/postchild-std-{}-dynamic",
            arch.as_str()
        ));
        let args = vec![
            "+ravenbsd".into(),
            "build".into(),
            "--release".into(),
            "--manifest-path".into(),
            root.join("tests/fixtures/postchild-std/Cargo.toml")
                .display()
                .to_string(),
            "--target".into(),
            target.into(),
            "--target-dir".into(),
            directory.display().to_string(),
        ];
        let spec = CommandSpec::new("cargo", args, root)
            .env("RUSTFLAGS", crate::brush::link_plan(root, arch))
            .env_remove("CARGO_ENCODED_RUSTFLAGS");
        if run(&spec)? != 0 {
            bail!("dynamic release postchild-std build failed");
        }
        let out = root.join(format!(
            "build/fixtures/postchild-std/{}/postchild-std",
            arch.as_str()
        ));
        fs::copy(directory.join(target).join("release/postchild-std"), &out)
            .context("cannot stage dynamic postchild-std")?;
        if arch == Arch::Aarch64 {
            build::patch_aarch64_textrel(&out)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dynamic_profiles_request_release_fixture_rebuilds() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let release = Profile::load(root, "release-test").unwrap();
        for (fixture, _, binary) in C_FIXTURES {
            assert!(requested(&release, fixture, binary));
        }
        assert!(requested(&release, "postchild-std", "postchild-std"));
        let production = Profile::load(root, "release").unwrap();
        for (fixture, _, binary) in C_FIXTURES {
            assert!(!requested(&production, fixture, binary));
        }
        assert!(!requested(&production, "postchild-std", "postchild-std"));
        for name in ["base", "vfsd-test", "0.1.0-ufs"] {
            let profile = Profile::load(root, name).unwrap();
            assert!(!requested(&profile, "postchild-std", "postchild-std"));
        }
    }
}
