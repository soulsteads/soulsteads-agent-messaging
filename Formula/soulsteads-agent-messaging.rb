class SoulsteadsAgentMessaging < Formula
  desc "Connect coding agents to messaging platforms"
  homepage "https://github.com/soulsteads/soulsteads-agent-messaging"
  url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.6.1/soulsteads-agent-messaging-v0.6.1-macos-arm64.tar.gz"
  sha256 "e872ae254dfd24931f3187ce4427070300bdd5352bf9b6b082f80228c685a5f7"
  license "Apache-2.0"

  depends_on arch: :arm64
  depends_on :macos

  def install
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
