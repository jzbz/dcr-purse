class DcrPurse < Formula
  desc "From-scratch Rust implementation of the Decred wallet daemon"
  homepage "https://github.com/jzbz/dcr-purse"
  version "__VERSION__"
  license "ISC"

  livecheck do
    url :stable
    strategy :github_latest
  end

  depends_on :linux
  depends_on arch: :x86_64

  url "https://github.com/jzbz/dcr-purse/releases/download/v__VERSION__/dcr-purse-v__VERSION__-x86_64-unknown-linux-gnu.tar.gz"
  sha256 "__SHA256_LINUX_X86_64__"

  def install
    bin.install "dcr-purse", "purse-backup", "treasurykey", "repaircfilters"
    doc.install "README.md", "SECURITY.md", "sample-dcr-purse.conf"
  end

  test do
    assert_match "dcr-purse version", shell_output("#{bin}/dcr-purse --version")
  end
end
