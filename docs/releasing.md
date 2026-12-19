# Como publicar um release

Os binários saem do workflow [`release.yml`](../.github/workflows/release.yml), disparado por uma tag `vX.Y.Z`. O [`ci.yml`](../.github/workflows/ci.yml) roda fmt, clippy e testes em macOS e Linux a cada push na `main` e em cada pull request.

## Alvos

| Alvo | Runner | Observação |
| --- | --- | --- |
| `aarch64-apple-darwin` | `macos-15` | Smoke test (`--version`) no próprio runner. |
| `x86_64-apple-darwin` | `macos-15` | Compilação cruzada; sem smoke test. |
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04`, container `rust:1.100-bookworm` | glibc 2.36; inclui `octryx-sandbox`. |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm`, mesmo container | glibc 2.36; inclui `octryx-sandbox`. |

Cada alvo vira `octryx-v<versão>-<alvo>.tar.gz` com o `.sha256` ao lado, montado por [`scripts/release/package.sh`](../scripts/release/package.sh). O release também leva um `SHA256SUMS` com todos. As notas são geradas pelo GitHub a partir dos commits e PRs desde a tag anterior.

## Passo a passo

1. Na `main` atualizada e com o CI verde, suba a versão em `Cargo.toml` (`[workspace.package] version`) e rode `cargo build` para atualizar o `Cargo.lock`.
2. Rode `scripts/check.sh`, `scripts/linux/check.sh` e `scripts/check-sensitive.sh --all`.
3. Commit (`release: vX.Y.Z`), push da `main`.
4. Opcional, ensaio sem publicar: `gh workflow run release.yml --ref main` compila e empacota os quatro alvos; os pacotes ficam como artefatos do run (`gh run download <id>`).
5. Crie e envie a tag: `git tag -a vX.Y.Z -m "Octryx vX.Y.Z" && git push origin vX.Y.Z`.
6. Acompanhe com `gh run watch`. O primeiro job confere que a tag bate com a versão do `Cargo.toml`; se não bater, nada é publicado.
7. Confira o release em <https://github.com/RogerFelipeNsk/octryx/releases> e teste o instalador:
   `curl -fsSL https://raw.githubusercontent.com/RogerFelipeNsk/octryx/main/scripts/install.sh | sh`.

Uma versão com hífen (`0.2.0-rc.1`) sai como pre-release. Para refazer um release que falhou no meio, apague o release e a tag (`gh release delete vX.Y.Z --cleanup-tag`), corrija na `main` e repita a partir do passo 5.

## Testar o instalador sem publicar

```bash
cargo build --release -p octryx-cli -p octryxd
scripts/release/package.sh aarch64-apple-darwin target/release
OCTRYX_VERSION=0.1.0 OCTRYX_INSTALL_DIR=/tmp/octryx-bin OCTRYX_DOWNLOAD_URL="file://$PWD/dist" sh scripts/install.sh
```

No Linux, o mesmo pelo container: `scripts/linux/check.sh sh -c '...'`, com `"$CARGO_TARGET_DIR/release"` como pasta dos binários.

## Limites

- Binários do macOS sem assinatura nem notarização (veja o README).
- Sem Homebrew, `.deb` ou `cargo binstall` por enquanto.
