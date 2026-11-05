//! WS-D: the known-commands registry backing the capability airlock.
//!
//! Static shipped data: real external tools a coding model plausibly reaches
//! for, with the category, typical acquisition source, and risk class the
//! grant card shows. Recognition here turns an unknown-command denial into a
//! governed acquisition loop; it never grants anything by itself.

/// Risk classes shown on the grant card. `Standard` tools read/write inside
/// the working tree; `Network` tools open sockets; `System` tools touch
/// machine state and deserve an extra look before granting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskClass {
    Standard,
    Network,
    System,
}

impl RiskClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Network => "network",
            Self::System => "system",
        }
    }
}

pub struct KnownCommand {
    pub name: &'static str,
    pub category: &'static str,
    /// Winget package id when a canonical one exists; `None` means the grant
    /// card offers only PATH resolution.
    pub winget_id: Option<&'static str>,
    pub risk: RiskClass,
}

macro_rules! known {
    ($name:literal, $category:literal, $winget:expr, $risk:ident) => {
        KnownCommand {
            name: $name,
            category: $category,
            winget_id: $winget,
            risk: RiskClass::$risk,
        }
    };
}

/// The shipped registry. Grouped by category; kept sorted-ish for review, but
/// lookup is by exact name.
pub const KNOWN_COMMANDS: &[KnownCommand] = &[
    // Version control
    known!("git-lfs", "version control", Some("GitHub.GitLFS"), Standard),
    known!("gh", "version control", Some("GitHub.cli"), Network),
    known!("hg", "version control", Some("Mercurial.Mercurial"), Standard),
    known!("svn", "version control", Some("TortoiseSVN.TortoiseSVN"), Standard),
    known!("gitui", "version control", Some("StephanDilly.gitui"), Standard),
    known!("lazygit", "version control", Some("JesseDuffield.lazygit"), Standard),
    known!("delta", "version control", Some("dandavison.delta"), Standard),
    known!("glab", "version control", Some("glab.glab"), Network),
    // Language toolchains
    known!("go", "language toolchain", Some("GoLang.Go"), Standard),
    known!("gofmt", "language toolchain", Some("GoLang.Go"), Standard),
    known!("java", "language toolchain", Some("EclipseAdoptium.Temurin.21.JDK"), Standard),
    known!("javac", "language toolchain", Some("EclipseAdoptium.Temurin.21.JDK"), Standard),
    known!("kotlin", "language toolchain", Some("JetBrains.Kotlin.Compiler"), Standard),
    known!("dotnet", "language toolchain", Some("Microsoft.DotNet.SDK.8"), Standard),
    known!("ruby", "language toolchain", Some("RubyInstallerTeam.Ruby.3.2"), Standard),
    known!("gem", "language toolchain", Some("RubyInstallerTeam.Ruby.3.2"), Network),
    known!("php", "language toolchain", Some("PHP.PHP.8.3"), Standard),
    known!("composer", "language toolchain", None, Network),
    known!("perl", "language toolchain", Some("StrawberryPerl.StrawberryPerl"), Standard),
    known!("lua", "language toolchain", Some("DEVCOM.Lua"), Standard),
    known!("deno", "language toolchain", Some("DenoLand.Deno"), Network),
    known!("zig", "language toolchain", Some("zig.zig"), Standard),
    known!("gcc", "language toolchain", None, Standard),
    known!("g++", "language toolchain", None, Standard),
    known!("clang", "language toolchain", Some("LLVM.LLVM"), Standard),
    known!("clang++", "language toolchain", Some("LLVM.LLVM"), Standard),
    known!("clang-format", "language toolchain", Some("LLVM.LLVM"), Standard),
    known!("clang-tidy", "language toolchain", Some("LLVM.LLVM"), Standard),
    known!("gdb", "language toolchain", None, System),
    known!("lldb", "language toolchain", Some("LLVM.LLVM"), System),
    known!("make", "build tool", Some("GnuWin32.Make"), Standard),
    known!("cmake", "build tool", Some("Kitware.CMake"), Standard),
    known!("ninja", "build tool", Some("Ninja-build.Ninja"), Standard),
    known!("meson", "build tool", Some("mesonbuild.meson"), Standard),
    known!("bazel", "build tool", Some("Bazel.Bazelisk"), Standard),
    known!("gradle", "build tool", Some("Gradle.Gradle"), Network),
    known!("mvn", "build tool", Some("Apache.Maven"), Network),
    known!("sccache", "build tool", Some("Mozilla.sccache"), Standard),
    known!("swift", "language toolchain", Some("Swift.Toolchain"), Standard),
    known!("elixir", "language toolchain", Some("Elixir.Elixir"), Standard),
    known!("erl", "language toolchain", Some("Erlang.ErlangOTP"), Standard),
    known!("ghc", "language toolchain", None, Standard),
    known!("cabal", "language toolchain", None, Network),
    known!("stack", "language toolchain", Some("commercialhaskell.stack"), Network),
    known!("opam", "language toolchain", None, Network),
    known!("dart", "language toolchain", Some("Google.DartSDK"), Standard),
    known!("flutter", "language toolchain", None, Network),
    known!("julia", "language toolchain", Some("Julialang.Julia"), Standard),
    known!("r", "language toolchain", Some("RProject.R"), Standard),
    known!("rscript", "language toolchain", Some("RProject.R"), Standard),
    // Rust ecosystem beyond the bootstrap manifest
    known!("rustup", "language toolchain", Some("Rustlang.Rustup"), Network),
    known!("rustfmt", "language toolchain", Some("Rustlang.Rustup"), Standard),
    known!("clippy-driver", "language toolchain", Some("Rustlang.Rustup"), Standard),
    known!("cargo-nextest", "language toolchain", None, Standard),
    known!("wasm-pack", "language toolchain", None, Network),
    known!("trunk", "language toolchain", None, Network),
    // JavaScript/web tooling
    known!("tsc", "web tooling", None, Standard),
    known!("eslint", "web tooling", None, Standard),
    known!("prettier", "web tooling", None, Standard),
    known!("vite", "web tooling", None, Network),
    known!("webpack", "web tooling", None, Standard),
    known!("esbuild", "web tooling", None, Standard),
    known!("swc", "web tooling", None, Standard),
    known!("tailwindcss", "web tooling", None, Standard),
    known!("playwright", "web tooling", None, Network),
    known!("cypress", "web tooling", None, Network),
    known!("storybook", "web tooling", None, Network),
    known!("next", "web tooling", None, Network),
    known!("astro", "web tooling", None, Network),
    known!("wrangler", "web tooling", None, Network),
    known!("netlify", "web tooling", None, Network),
    known!("vercel", "web tooling", None, Network),
    // Python ecosystem
    known!("uv", "python tooling", Some("astral-sh.uv"), Network),
    known!("uvx", "python tooling", Some("astral-sh.uv"), Network),
    known!("pipx", "python tooling", None, Network),
    known!("poetry", "python tooling", Some("Python.Poetry"), Network),
    known!("ruff", "python tooling", Some("astral-sh.ruff"), Standard),
    known!("black", "python tooling", None, Standard),
    known!("mypy", "python tooling", None, Standard),
    known!("pytest", "python tooling", None, Standard),
    known!("flake8", "python tooling", None, Standard),
    known!("isort", "python tooling", None, Standard),
    known!("conda", "python tooling", Some("Anaconda.Miniconda3"), Network),
    known!("jupyter", "python tooling", None, Network),
    // Containers & orchestration
    known!("docker", "containers", Some("Docker.DockerDesktop"), System),
    known!("docker-compose", "containers", Some("Docker.DockerDesktop"), System),
    known!("podman", "containers", Some("RedHat.Podman"), System),
    known!("kubectl", "containers", Some("Kubernetes.kubectl"), Network),
    known!("helm", "containers", Some("Helm.Helm"), Network),
    known!("minikube", "containers", Some("Kubernetes.minikube"), System),
    known!("kind", "containers", Some("Kubernetes.kind"), System),
    known!("k9s", "containers", Some("Derailed.k9s"), Network),
    known!("skaffold", "containers", Some("Google.Skaffold"), Network),
    // Cloud CLIs
    known!("aws", "cloud cli", Some("Amazon.AWSCLI"), Network),
    known!("az", "cloud cli", Some("Microsoft.AzureCLI"), Network),
    known!("gcloud", "cloud cli", Some("Google.CloudSDK"), Network),
    known!("terraform", "cloud cli", Some("Hashicorp.Terraform"), Network),
    known!("pulumi", "cloud cli", Some("Pulumi.Pulumi"), Network),
    known!("ansible", "cloud cli", None, Network),
    known!("vagrant", "cloud cli", Some("Hashicorp.Vagrant"), System),
    known!("packer", "cloud cli", Some("Hashicorp.Packer"), Network),
    known!("flyctl", "cloud cli", None, Network),
    known!("heroku", "cloud cli", Some("Heroku.HerokuCLI"), Network),
    known!("doctl", "cloud cli", Some("DigitalOcean.Doctl"), Network),
    known!("supabase", "cloud cli", Some("Supabase.CLI"), Network),
    // Databases
    known!("psql", "database", Some("PostgreSQL.PostgreSQL.16"), Network),
    known!("pg_dump", "database", Some("PostgreSQL.PostgreSQL.16"), Network),
    known!("mysql", "database", Some("Oracle.MySQL"), Network),
    known!("sqlite3", "database", Some("SQLite.SQLite"), Standard),
    known!("mongosh", "database", Some("MongoDB.Shell"), Network),
    known!("redis-cli", "database", None, Network),
    known!("duckdb", "database", Some("DuckDB.cli"), Standard),
    // Network & transfer
    known!("ssh", "network", None, Network),
    known!("scp", "network", None, Network),
    known!("sftp", "network", None, Network),
    known!("rsync", "network", None, Network),
    known!("ping", "network", None, Network),
    known!("nslookup", "network", None, Network),
    known!("dig", "network", None, Network),
    known!("nc", "network", None, Network),
    known!("nmap", "network", Some("Insecure.Nmap"), Network),
    known!("openssl", "network", Some("ShiningLight.OpenSSL.Light"), Standard),
    known!("websocat", "network", None, Network),
    known!("grpcurl", "network", Some("FullStoryDev.grpcurl"), Network),
    known!("ngrok", "network", Some("Ngrok.Ngrok"), Network),
    known!("mkcert", "network", Some("FiloSottile.mkcert"), System),
    // Text/data processing beyond the builtin closure
    known!("jq", "data processing", Some("jqlang.jq"), Standard),
    known!("yq", "data processing", Some("MikeFarah.yq"), Standard),
    known!("xsv", "data processing", None, Standard),
    known!("miller", "data processing", Some("Miller.Miller"), Standard),
    known!("pandoc", "data processing", Some("JohnMacFarlane.Pandoc"), Standard),
    known!("fzf", "data processing", Some("junegunn.fzf"), Standard),
    known!("fd", "data processing", Some("sharkdp.fd"), Standard),
    known!("bat", "data processing", Some("sharkdp.bat"), Standard),
    known!("hexdump", "data processing", None, Standard),
    known!("xxd", "data processing", None, Standard),
    known!("column", "data processing", None, Standard),
    known!("iconv", "data processing", None, Standard),
    known!("dos2unix", "data processing", None, Standard),
    known!("shellcheck", "data processing", Some("koalaman.shellcheck"), Standard),
    known!("shfmt", "data processing", Some("mvdan.shfmt"), Standard),
    known!("hyperfine", "data processing", Some("sharkdp.hyperfine"), Standard),
    known!("tokei", "data processing", Some("XAMPPRocky.tokei"), Standard),
    known!("just", "build tool", Some("Casey.Just"), Standard),
    known!("task", "build tool", Some("Task.Task"), Standard),
    known!("watchexec", "build tool", Some("watchexec.watchexec"), Standard),
    known!("entr", "build tool", None, Standard),
    // Archives & compression beyond the builtin closure
    known!("7z", "archives", Some("7zip.7zip"), Standard),
    known!("gzip", "archives", None, Standard),
    known!("gunzip", "archives", None, Standard),
    known!("bzip2", "archives", None, Standard),
    known!("xz", "archives", None, Standard),
    known!("zstd", "archives", Some("Facebook.Zstandard"), Standard),
    // Media & documents
    known!("ffmpeg", "media", Some("Gyan.FFmpeg"), Standard),
    known!("ffprobe", "media", Some("Gyan.FFmpeg"), Standard),
    known!("magick", "media", Some("ImageMagick.ImageMagick"), Standard),
    known!("convert", "media", Some("ImageMagick.ImageMagick"), Standard),
    known!("gs", "media", Some("ArtifexSoftware.GhostScript"), Standard),
    known!("exiftool", "media", Some("OliverBetz.ExifTool"), Standard),
    known!("yt-dlp", "media", Some("yt-dlp.yt-dlp"), Network),
    known!("tesseract", "media", Some("UB-Mannheim.TesseractOCR"), Standard),
    known!("inkscape", "media", Some("Inkscape.Inkscape"), Standard),
    known!("blender", "media", Some("BlenderFoundation.Blender"), Standard),
    // Editors & inspection
    known!("code", "editor", Some("Microsoft.VisualStudioCode"), Standard),
    known!("nvim", "editor", Some("Neovim.Neovim"), Standard),
    known!("vim", "editor", Some("vim.vim"), Standard),
    known!("nano", "editor", None, Standard),
    known!("less", "editor", Some("jftuga.less"), Standard),
    known!("more", "editor", None, Standard),
    known!("tree", "editor", None, Standard),
    known!("file", "editor", None, Standard),
    known!("strings", "editor", None, Standard),
    // AI / ML tooling
    known!("ollama", "ai tooling", Some("Ollama.Ollama"), Network),
    known!("huggingface-cli", "ai tooling", None, Network),
    known!("claude", "ai tooling", None, Network),
    known!("codex", "ai tooling", None, Network),
    // System inspection (grantable, but system-risk)
    known!("systeminfo", "system", None, System),
    known!("tasklist", "system", None, System),
    known!("taskkill", "system", None, System),
    known!("wmic", "system", None, System),
    known!("netstat", "system", None, System),
    known!("ipconfig", "system", None, System),
    known!("whoami", "system", None, Standard),
    known!("hostname", "system", None, Standard),
    known!("uname", "system", None, Standard),
    known!("top", "system", None, System),
    known!("htop", "system", None, System),
];

pub fn lookup(command: &str) -> Option<&'static KnownCommand> {
    KNOWN_COMMANDS
        .iter()
        .find(|known| known.name.eq_ignore_ascii_case(command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_names_are_unique_and_lowercase() {
        let mut seen = std::collections::BTreeSet::new();
        for known in KNOWN_COMMANDS {
            assert_eq!(known.name, known.name.to_ascii_lowercase(), "{}", known.name);
            assert!(seen.insert(known.name), "duplicate registry entry: {}", known.name);
            assert!(!known.category.is_empty());
        }
        assert!(
            KNOWN_COMMANDS.len() >= 140,
            "registry should cover the broad tool surface, got {}",
            KNOWN_COMMANDS.len()
        );
    }

    #[test]
    fn registry_never_shadows_builtins_or_steer_table() {
        for known in KNOWN_COMMANDS {
            assert!(
                !super::super::builtins::is_builtin(known.name),
                "{} is a builtin and must not be in the airlock registry",
                known.name
            );
            assert!(
                super::super::steer::alias_steer(known.name).is_none(),
                "{} has a builtin alias steer and must not be in the airlock registry",
                known.name
            );
            assert!(
                super::super::steer::policy_steer(known.name).is_none(),
                "{} is a permanent policy denial and must not be in the airlock registry",
                known.name
            );
        }
    }
}
