class SoulsteadsAgentMessaging < Formula
  desc "Connect coding agents to messaging platforms"
  homepage "https://github.com/soulsteads/soulsteads-agent-messaging"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.6.1/soulsteads-agent-messaging-v0.6.1-macos-arm64.tar.gz"
      sha256 "e872ae254dfd24931f3187ce4427070300bdd5352bf9b6b082f80228c685a5f7"
    end

    on_intel do
      url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.6.1/soulsteads-agent-messaging-v0.6.1-macos-x86_64.tar.gz"
      sha256 "d1db0ea89060ec8362bcd220a2f331537b4e49085788e712a519451c7e303aba"
    end
  end

  on_linux do
    url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.6.1/soulsteads-agent-messaging-v0.6.1-linux-x86_64.tar.gz"
    sha256 "ee54acf9512fbf46400cc91298c2758d0261b94429e549a4b714811895f0ece8"

    depends_on arch: :x86_64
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
    assert_match "soulsteads-messaging", shell_output("#{bin}/soulsteads-messaging --help")
    %w[LICENSE NOTICE MPL-SOURCE.md dependency-notices/INDEX.tsv].each do |entry|
      assert_path_exists pkgshare/entry
    end
  end
end
