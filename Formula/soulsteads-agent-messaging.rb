class SoulsteadsAgentMessaging < Formula
  desc "Connect coding agents to messaging platforms"
  homepage "https://github.com/soulsteads/soulsteads-agent-messaging"
  version "0.7.0"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.7.0/soulsteads-agent-messaging-v0.7.0-macos-arm64.tar.gz"
      sha256 "fd0f6ba3b84f0f63273bda1ed6455c7b4becad8218099c8140ca7558eefe6317"
    end

    on_intel do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.7.0/soulsteads-agent-messaging-v0.7.0-macos-x86_64.tar.gz"
      sha256 "694ca39b668aed1d73420b4dc3dec76a4aeec54d3c512250f348a6149b2d57dc"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.7.0/soulsteads-agent-messaging-v0.7.0-linux-aarch64.tar.gz"
      sha256 "0165108b622331833ca8f58ad2670880b4e03433f4ca31fcf4dd3bef1e89816f"
    end

    on_intel do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.7.0/soulsteads-agent-messaging-v0.7.0-linux-x86_64.tar.gz"
      sha256 "700fc449de731091f72675c21985e68a0847ce11c74e040301b8b49a72d42275"
    end
  end

  def install
    if OS.linux?
      glibc = Utils.safe_popen_read("/usr/bin/getconf", "GNU_LIBC_VERSION")[/\Aglibc (\d+\.\d+)\s*\z/, 1]
      odie "Agent Messaging requires system glibc 2.39 or newer on Linux." unless glibc && Version.new(glibc) >= Version.new("2.39")
    end

    bin.install "soulsteads-messaging"
    pkgshare.install "LICENSE", "NOTICE", "MPL-SOURCE.md", "dependency-notices"
  end

  test do
    assert_equal "soulsteads-agent-messaging #{version}\n", shell_output("#{bin}/soulsteads-messaging --version")
    assert_match "soulsteads-messaging", shell_output("#{bin}/soulsteads-messaging --help")
    %w[LICENSE NOTICE MPL-SOURCE.md dependency-notices/INDEX.tsv].each do |entry|
      assert_path_exists pkgshare/entry
      refute_empty (pkgshare/entry).read
    end
  end
end
