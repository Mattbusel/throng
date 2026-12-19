class Throng < Formula
  desc "Coding agents that only hand back changes your build and tests passed"
  homepage "https://github.com/Mattbusel/throng"
  version "0.5.15"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/Mattbusel/throng/releases/download/v0.5.15/throng-aarch64-apple-darwin.tar.gz"
      sha256 "000b6653fcca857273446f63ab03bdee56020c38517d87932f4953098b350d0b"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mattbusel/throng/releases/download/v0.5.15/throng-x86_64-unknown-linux-musl.tar.gz"
      sha256 "30cf9be135d729d201c870272c5feaaa322a1fa1163d9ca851bd11fe2cd9e4b9"
    end
    on_arm do
      url "https://github.com/Mattbusel/throng/releases/download/v0.5.15/throng-aarch64-unknown-linux-musl.tar.gz"
      sha256 "576f650a1a9f8716665c6cc837a88ba497dc57b8f1b25a5a0732e724ffb68d66"
    end
  end

  def install
    bin.install "throng"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/throng --version")
  end
end
