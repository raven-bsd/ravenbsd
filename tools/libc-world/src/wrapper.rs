// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The generated compiler wrapper and CMake toolchain file (section 4.4).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::model::{linux_triple, triple};

/// Link mode of a generated wrapper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkMode {
    /// `libc.a` first.
    Static,
    /// `libc.so.1` through the loader.
    Dynamic,
}

impl LinkMode {
    /// Parse the CLI value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "static" => Some(Self::Static),
            "dynamic" => Some(Self::Dynamic),
            _ => None,
        }
    }

    /// The wire text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Dynamic => "dynamic",
        }
    }
}

/// Render the `raven-cc` POSIX `sh` wrapper.
#[must_use]
pub fn wrapper_script(arch: &str, sysroot: &Path, link: LinkMode, objcopy: Option<&str>) -> String {
    let triple = triple(arch).unwrap_or_else(|| format!("{arch}-unknown-ravenbsd"));
    let link_triple = linux_triple(arch).unwrap_or_else(|| triple.clone());
    let sysroot = sysroot.display();
    let objcopy = objcopy.unwrap_or_default();
    let shared = r#"if [ "$shared" = 1 ]; then
  SHARED_BUILTINS=
  if [ -f "$SYSROOT/usr/lib/libclang_rt.builtins.a" ]; then
    SHARED_BUILTINS=$SYSROOT/usr/lib/libclang_rt.builtins.a
  else
    resource=$(clang -print-resource-dir 2>/dev/null || true)
    candidate=$resource/lib/linux/libclang_rt.builtins-${TRIPLE%%-*}.a
    if [ -f "$candidate" ]; then SHARED_BUILTINS=$candidate; fi
  fi
  SHARED_RUNTIME=
  if [ -n "$SHARED_BUILTINS" ]; then
    objcopy=${LLVM_OBJCOPY:-$OBJCOPY}
    if [ -z "$objcopy" ] || ! "$objcopy" --help 2>/dev/null | grep -q -- '--set-symbol-visibility'; then
      objcopy=$(command -v llvm-objcopy 2>/dev/null || true)
    fi
    if [ -z "$objcopy" ] || ! "$objcopy" --help 2>/dev/null | grep -q -- '--set-symbol-visibility'; then
      echo "raven-cc: llvm-objcopy with --set-symbol-visibility is required for shared links" >&2
      exit 1
    fi
    nm=$(dirname "$objcopy")/llvm-nm
    if [ ! -x "$nm" ]; then nm=$(command -v llvm-nm 2>/dev/null || true); fi
    if [ -z "$nm" ]; then
      echo "raven-cc: llvm-nm is required for shared links" >&2
      exit 1
    fi
    SHARED_RUNTIME=$(mktemp "${TMPDIR:-/tmp}/raven-builtins.XXXXXX")
    opts=
    for sym in $("$nm" --defined-only --extern-only --format=posix "$SHARED_BUILTINS" 2>/dev/null | awk '$1 !~ /:$/ && $1 != "" {print $1}' | sort -u); do
      opts="$opts --set-symbol-visibility=$sym=default"
    done
    if [ -z "$opts" ] || ! "$objcopy" $opts "$SHARED_BUILTINS" "$SHARED_RUNTIME"; then
      rm -f "$SHARED_RUNTIME"
      echo "raven-cc: cannot make the compiler builtins global for a shared link" >&2
      exit 1
    fi
  fi
  SHARED_LIBC=
  if [ -f "$SYSROOT/usr/lib/libc.a" ] || [ -f "$SYSROOT/usr/lib/libc.so.1" ] || [ -f "$SYSROOT/lib/libc.so.1" ]; then
    SHARED_LIBC=-lc
  fi
  if [ -n "$SHARED_RUNTIME" ]; then
    if clang $LINKCOMMON $LINKER -nostdlib -nostartfiles -shared "$@" -x none -L"$SYSROOT/lib" -L"$SYSROOT/usr/lib" "$SHARED_RUNTIME" $SHARED_LIBC -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 -Wno-unused-command-line-argument; then rc=0; else rc=$?; fi
    rm -f "$SHARED_RUNTIME"
    exit $rc
  fi
  exec clang $LINKCOMMON $LINKER -nostdlib -nostartfiles -shared "$@" -x none -L"$SYSROOT/lib" -L"$SYSROOT/usr/lib" $SHARED_LIBC -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 -Wno-unused-command-line-argument
fi
"#;
    let executable = match link {
        LinkMode::Static => "BUILTINS=\n\
             if [ -f \"$SYSROOT/usr/lib/libclang_rt.builtins.a\" ]; then\n\
               BUILTINS=$SYSROOT/usr/lib/libclang_rt.builtins.a\n\
             else\n\
               resource=$(clang -print-resource-dir 2>/dev/null || true)\n\
               candidate=$resource/lib/linux/libclang_rt.builtins-${TRIPLE%%-*}.a\n\
               if [ -f \"$candidate\" ]; then BUILTINS=$candidate; fi\n\
             fi\n\
             UNWIND=\n\
             if [ -f \"$SYSROOT/usr/lib/libunwind.a\" ]; then UNWIND=\"$SYSROOT/usr/lib/libunwind.a\"; else\n\
             libgcc=$(clang -print-libgcc-file-name 2>/dev/null || true)\n\
             if [ -n \"$libgcc\" ] && [ -f \"${libgcc%/*}/libgcc_eh.a\" ]; then UNWIND=${libgcc%/*}/libgcc_eh.a; fi\n\
             fi\n\
             clang $LINKCOMMON $LINKER -nostdlib -nostartfiles -static -Wl,--eh-frame-hdr -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 -Wno-unused-command-line-argument \\\n  \
             \"$SYSROOT/usr/lib/crt1.o\" \"$SYSROOT/usr/lib/crti.o\" \"$@\" -x none -L\"$SYSROOT/lib\" -L\"$SYSROOT/usr/lib\" $BUILTINS $UNWIND -lc \"$SYSROOT/usr/lib/crtn.o\"\n\
             chmod a-x \"$OUT\" 2>/dev/null || true\n"
            .to_string(),
        LinkMode::Dynamic => "BUILTINS=\n\
             if [ -f \"$SYSROOT/usr/lib/libclang_rt.builtins.a\" ]; then\n\
               BUILTINS=$SYSROOT/usr/lib/libclang_rt.builtins.a\n\
             else\n\
               resource=$(clang -print-resource-dir 2>/dev/null || true)\n\
               candidate=$resource/lib/linux/libclang_rt.builtins-${TRIPLE%%-*}.a\n\
               if [ -f \"$candidate\" ]; then BUILTINS=$candidate; fi\n\
             fi\n\
             clang $LINKCOMMON $LINKER -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/libexec/ld-elf.so.1 -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 -Wno-unused-command-line-argument \\\n  \"$SYSROOT/usr/lib/Scrt1.o\" \"$SYSROOT/usr/lib/crti.o\" \"$@\" -x none -L\"$SYSROOT/lib\" -L\"$SYSROOT/usr/lib\" $BUILTINS -lc \"$SYSROOT/usr/lib/crtn.o\"\n\
             chmod a-x \"$OUT\" 2>/dev/null || true\n".to_string(),
    };
    let pic = if link == LinkMode::Dynamic {
        " -fPIC"
    } else {
        ""
    };
    format!(
        "#!/bin/sh\n\
         # GENERATED by libc-world; do not edit\n\
         set -eu\n\
         TRIPLE={triple}\n\
         LINKTRIPLE={link_triple}\n\
         SYSROOT={sysroot}\n\
         OBJCOPY={objcopy}\n\
         LOG=${{RAVEN_WORLD_LOG:-}}\n\
         COMMON=\"--target=$TRIPLE --sysroot=$SYSROOT -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 -D__ELF__=1{pic} -Werror=implicit-function-declaration -Werror=int-conversion -Wno-error=incompatible-pointer-types\"\n\
         LINKER=-fuse-ld=lld\n\
         LINKCOMMON=\"$COMMON --target=$LINKTRIPLE\"\n\
         ASCOMMON=\"--target=$TRIPLE --sysroot=$SYSROOT{pic}\"\n\
         mode=link; mflag=0; shared=0; partial=0; is_asm=0; asm_lang=; OUT=a.out; MF=; prev=; pthread=0\n\
         case \"$1\" in\n\
         \x20\x20-print-multi-os-directory|-print-multiarch) printf '.\\n'; exit 0 ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
         \x20\x20if [ \"$prev\" = \"-o\" ]; then OUT=$a; fi\n\
         \x20\x20if [ \"$prev\" = \"-x\" ] && [ \"$a\" = \"assembler\" ]; then is_asm=1; asm_lang=assembler; fi\n\
         \x20\x20if [ \"$prev\" = \"-MF\" ]; then MF=$a; fi\n\
         \x20\x20case $a in\n\
         \x20\x20\x20\x20*.s) if [ \"$prev\" != \"-o\" ] && [ \"${{a#-}}\" = \"$a\" ]; then is_asm=1; asm_lang=assembler; fi ;;\n\
         \x20\x20\x20\x20*.S) if [ \"$prev\" != \"-o\" ] && [ \"${{a#-}}\" = \"$a\" ]; then is_asm=1; asm_lang=assembler-with-cpp; fi ;;\n\
         \x20\x20\x20\x20-c|-S|-E) mode=compile ;;\n\
         \x20\x20\x20\x20-M|-MM) mode=compile; mflag=1 ;;\n\
         \x20\x20\x20\x20-MD|-MMD|-MF|-MT|-MQ) mflag=1 ;;\n\
         \x20\x20\x20\x20-Wp,-MD,*) mflag=1; MF=${{a#-Wp,-MD,}} ;;\n\
         \x20\x20\x20\x20-Wp,-MMD,*) mflag=1; MF=${{a#-Wp,-MMD,}} ;;\n\
         \x20\x20\x20\x20-shared) shared=1 ;;\n\
         \x20\x20\x20\x20-r|-Wl,-r) partial=1 ;;\n\
         \x20\x20\x20\x20-pthread|-pthreads) pthread=1 ;;\n\
         \x20\x20esac\n\
         \x20\x20prev=$a\n\
         done\n\
         n=$#; i=0\n\
         while [ $i -lt $n ]; do\n\
         \x20\x20a=$1; shift\n\
         \x20\x20case $a in\n\
         \x20\x20\x20\x20-fbuilding-libgcc) ;;\n\
         \x20\x20\x20\x20-prefer-pic|-prefer-non-pic) ;;\n\
         \x20\x20\x20\x20*) set -- \"$@\" \"$a\" ;;\n\
         \x20\x20esac\n\
         \x20\x20i=$((i+1))\n\
         done\n\
         if [ \"$pthread\" = 1 ]; then COMMON=\"$COMMON -D_REENTRANT\"; fi\n\
         if [ \"$mode\" = compile ] && [ \"$mflag\" = 1 ]; then\n\
         \x20\x20n=$#; i=0\n\
         \x20\x20while [ $i -lt $n ]; do\n\
         \x20\x20\x20\x20a=$1; shift\n\
         \x20\x20\x20\x20case $a in\n\
         \x20\x20\x20\x20\x20\x20-Wp,-MD,*) set -- \"$@\" -MD -MF \"${{a#-Wp,-MD,}}\" ;;\n\
         \x20\x20\x20\x20\x20\x20-Wp,-MMD,*) set -- \"$@\" -MMD -MF \"${{a#-Wp,-MMD,}}\" ;;\n\
         \x20\x20\x20\x20\x20\x20*) set -- \"$@\" \"$a\" ;;\n\
         \x20\x20\x20\x20esac\n\
         \x20\x20\x20\x20i=$((i+1))\n\
         \x20\x20done\n\
         fi\n\
         if [ \"$mode\" = link ]; then\n\
         \x20\x20n=$#; i=0\n\
         \x20\x20while [ $i -lt $n ]; do\n\
         \x20\x20\x20\x20a=$1; shift\n\
         \x20\x20\x20\x20case $a in\n\
         \x20\x20\x20\x20\x20\x20-Wa,*) set -- \"$@\" -Wl,-z,noexecstack ;;\n\
         \x20\x20\x20\x20\x20\x20*) set -- \"$@\" \"$a\" ;;\n\
         \x20\x20\x20\x20esac\n\
         \x20\x20\x20\x20i=$((i+1))\n\
         \x20\x20done\n\
         fi\n\
         [ -n \"$LOG\" ] && mkdir -p \"$LOG\"\n\
         if [ \"$mode\" = compile ]; then\n\
         \x20\x20[ -n \"$LOG\" ] && echo \"compile $*\" >> \"$LOG/calls.log\"\n\
         \x20\x20if [ \"$is_asm\" = 1 ]; then\n\
         \x20\x20\x20\x20n=$#; i=0; prev=\n\
         \x20\x20\x20\x20while [ $i -lt $n ]; do\n\
         \x20\x20\x20\x20\x20\x20a=$1; shift\n\
         \x20\x20\x20\x20\x20\x20if [ \"$prev\" = \"-x\" ]; then prev=; i=$((i+1)); continue; fi\n\
         \x20\x20\x20\x20\x20\x20if [ \"$a\" = \"-x\" ]; then prev=$a; i=$((i+1)); continue; fi\n\
         \x20\x20\x20\x20\x20\x20set -- \"$@\" \"$a\"\n\
         \x20\x20\x20\x20\x20\x20i=$((i+1))\n\
         \x20\x20\x20\x20done\n\
         \x20\x20\x20\x20if [ -n \"$asm_lang\" ]; then exec clang $ASCOMMON -x \"$asm_lang\" \"$@\"; fi\n\
         \x20\x20\x20\x20exec clang $ASCOMMON \"$@\"\n\
         \x20\x20fi\n\
         \x20\x20if [ \"$mflag\" = 0 ] && [ -n \"$LOG\" ]; then\n\
         \x20\x20\x20\x20mkdir -p \"$LOG/deps\"\n\
         \x20\x20\x20\x20exec clang $COMMON \"$@\" -Wno-unused-command-line-argument -MD -MF \"$LOG/deps/$$.d\"\n\
         \x20\x20fi\n\
         \x20\x20if [ -n \"$LOG\" ]; then\n\
         \x20\x20\x20\x20if clang $COMMON \"$@\" -Wno-unused-command-line-argument; then rc=0; else rc=$?; fi\n\
         \x20\x20\x20\x20dep=$MF\n\
         \x20\x20\x20\x20if [ -z \"$dep\" ] && [ -n \"$OUT\" ]; then dep=${{OUT%.o}}.d; fi\n\
         \x20\x20\x20\x20mkdir -p \"$LOG/deps\"\n\
         \x20\x20\x20\x20if [ -n \"$dep\" ]; then cp \"$dep\" \"$LOG/deps/$$.d\" 2>/dev/null || true; fi\n\
         \x20\x20\x20\x20exit $rc\n\
         \x20\x20fi\n\
         \x20\x20exec clang $COMMON \"$@\" -Wno-unused-command-line-argument\n\
         fi\n\
         [ -n \"$LOG\" ] && echo \"link $*\" >> \"$LOG/calls.log\"\n\
         if [ \"$partial\" = 1 ]; then exec clang $LINKCOMMON $LINKER -nostdlib \"$@\" -Wno-unused-command-line-argument; fi\n\
         {shared}{executable}"
    )
}

/// Write the wrapper with mode 0755.
pub fn write_wrapper(path: &Path, arch: &str, sysroot: &Path, link: LinkMode) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let objcopy = host_llvm_objcopy();
    fs::write(
        path,
        wrapper_script(arch, sysroot, link, objcopy.as_deref()),
    )
    .with_context(|| format!("cannot write {}", path.display()))?;
    set_executable(path)?;
    Ok(())
}

/// Locate the host `llvm-objcopy` from the toolchain that runs the build.
///
/// Package build steps run with a cleared environment, so the wrapper cannot
/// ask rustup for its toolchain at link time. Resolve the path once here, while
/// the build orchestrator still has its environment, and fall back to `PATH` in
/// the wrapper when this lookup fails.
fn host_llvm_objcopy() -> Option<String> {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    if !sysroot.status.success() {
        return None;
    }
    let host = Command::new("rustc").args(["-vV"]).output().ok()?;
    if !host.status.success() {
        return None;
    }
    let host = String::from_utf8_lossy(&host.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: "))?
        .to_string();
    let path = Path::new(String::from_utf8_lossy(&sysroot.stdout).trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/llvm-objcopy");
    path.is_file().then(|| path.display().to_string())
}

fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

/// Render the CMake toolchain file.
#[must_use]
pub fn toolchain_cmake(
    arch: &str,
    system_name: &str,
    compiler: &Path,
    sysroot: &Path,
    roots: &[PathBuf],
    mode: LinkMode,
) -> String {
    let triple = triple(arch).unwrap_or_else(|| format!("{arch}-unknown-ravenbsd"));
    let cxx = compiler.with_file_name("raven-c++");
    let suffixes = match mode {
        LinkMode::Static => {
            "set(CMAKE_FIND_LIBRARY_SUFFIXES \".a\")\nset(OPENSSL_USE_STATIC_LIBS ON CACHE BOOL \"\")\n"
        }
        LinkMode::Dynamic => "",
    };
    let mut find_roots = String::new();
    if !roots.is_empty() {
        let list: Vec<String> = std::iter::once(sysroot.join("usr").display().to_string())
            .chain(
                roots
                    .iter()
                    .map(|root| root.join("usr").display().to_string()),
            )
            .collect();
        find_roots = format!("set(CMAKE_FIND_ROOT_PATH {})\n", list.join(" "));
    }
    format!(
        "set(CMAKE_SYSTEM_NAME {system_name})\n\
         set(CMAKE_SYSTEM_PROCESSOR {arch})\n\
         set(CMAKE_C_COMPILER {compiler})\n\
         set(CMAKE_C_COMPILER_TARGET {triple})\n\
         set(CMAKE_CXX_COMPILER {cxx})\n\
         set(CMAKE_CXX_COMPILER_TARGET {triple})\n\
         set(CMAKE_SYSROOT {sysroot})\n\
         set(CMAKE_TRY_COMPILE_TARGET_TYPE EXECUTABLE)\n\
         {find_roots}{suffixes}set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)\n\
         set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)\n\
         set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)\n\
         set(UNIX 1)\n\
         set(CMAKE_PROJECT_INCLUDE ${{CMAKE_CURRENT_LIST_FILE}})\n",
        compiler = compiler.display(),
        cxx = cxx.display(),
        sysroot = sysroot.display(),
    )
}

/// Render the `raven-c++` driver next to the C wrapper.
///
/// The driver adds the staged libc++ include directory and the staged C++
/// runtime archives. `-nostdinc++` in the caller's arguments suppresses the
/// default include directory, exactly like a base-system C++ driver: that is
/// how libc++ builds itself from its own generated headers without picking up
/// an already-installed copy.
#[must_use]
pub fn cxx_wrapper_script(sysroot: &Path) -> String {
    let sysroot = sysroot.display();
    format!(
        "#!/bin/sh\n\
         # GENERATED by libc-world; do not edit\n\
         set -eu\n\
         SYSROOT={sysroot}\n\
         CXXINC=-I\"$SYSROOT/usr/include/c++/v1\"\n\
         LINK=1\n\
         for a in \"$@\"; do\n\
         \x20 case $a in\n\
         \x20   -c|-S|-E|-M|-MM|-fsyntax-only) LINK=0 ;;\n\
         \x20 esac\n\
         \x20 if [ \"$a\" = -nostdinc++ ]; then CXXINC=; fi\n\
         done\n\
         if [ \"$LINK\" = 1 ]; then\n\
         \x20 exec \"$(dirname \"$0\")/raven-cc\" -stdlib=libc++ -nostdinc++ -D__ELF__=1 \\\n\
         \x20   $CXXINC \"$@\" \\\n\
         \x20   -L\"$SYSROOT/usr/lib\" -lc++ -lcxxrt -lunwind\n\
         fi\n\
         exec \"$(dirname \"$0\")/raven-cc\" -x c++ -nostdinc++ -D__ELF__=1 \\\n\
         \x20 $CXXINC \"$@\"\n"
    )
}

/// Write the `raven-c++` driver and make it executable.
///
/// # Errors
/// I/O.
pub fn write_cxx_wrapper(path: &Path, sysroot: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, cxx_wrapper_script(sysroot))
        .with_context(|| format!("cannot write {}", path.display()))?;
    set_executable(path)
}

/// Write the CMake toolchain file.
pub fn write_toolchain_cmake(
    path: &Path,
    arch: &str,
    system_name: &str,
    compiler: &Path,
    sysroot: &Path,
    roots: &[PathBuf],
    mode: LinkMode,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        toolchain_cmake(arch, system_name, compiler, sysroot, roots, mode),
    )
    .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
#[path = "wrapper_ut.rs"]
mod tests;
