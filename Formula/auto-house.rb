class AutoHouse < Formula
  desc "Standalone multi-language AST structural scanner, call tree, and scoped AI editor ( ah )"
  GITHUB_REPO = "youba-eba/auto-house".freeze

  homepage "https://github.com/#{GITHUB_REPO}"
  version "0.7.4"
  license :cannot_represent # MITNC-1.1 ( see LICENSE )

  # Template checksum slots ( populated from release `.sha256` sidecars when syncing to `youba-eba/homebrew-tap` )
  on_macos do
    on_arm do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v#{version}/auto-house-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "__SHA256_MACOS_AARCH64__"
    end
    on_intel do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v#{version}/auto-house-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "__SHA256_MACOS_X86_64__"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v#{version}/auto-house-v#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "__SHA256_LINUX_AARCH64__"
    end
    on_intel do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v#{version}/auto-house-v#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "__SHA256_LINUX_X86_64__"
    end
  end

  def install
    bin.install "ah"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ah --version")
  end
end
