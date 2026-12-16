class SoulsteadsAgentMessaging < Formula
  desc "Connect coding agents to messaging platforms"
  homepage "https://github.com/soulsteads/soulsteads-agent-messaging"
  url "https://github.com/soulsteads/soulsteads-agent-messaging/releases/download/v0.6.0/soulsteads-agent-messaging-v0.6.0-macos-arm64.tar.gz"
  # Draft: replace with the digest of the verified release archive before merge.
  sha256 "PENDING_VERIFIED_MACOS_ARCHIVE_SHA256"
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
