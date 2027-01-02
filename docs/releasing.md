# Como publicar um release

Os binários saem do workflow [`release.yml`](../.github/workflows/release.yml), disparado por uma tag `vX.Y.Z`. O [`ci.yml`](../.github/workflows/ci.yml) roda fmt, clippy e testes em macOS e Linux a cada push na `main` e em cada pull request.

## Alvos

| Alvo | Runner | Observação |
| --- | --- | --- |
| `aarch64-apple-darwin` | `macos-15` | Smoke test (`--version`) no próprio runner. |
| `x86_64-apple-darwin` | `macos-15` | Compilação cruzada; sem smoke test. |
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04`, container `rust:1.100-bookworm` | glibc 2.36; inclui `octryx-sandbox`. |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm`, mesmo container | glibc 2.36; inclui `octryx-sandbox`. |

Cada alvo vira `octryx-v<versão>-<alvo>.tar.gz` com o `.sha256` ao lado, montado por [`scripts/release/package.sh`](../scripts/release/package.sh). O Desktop é distribuído separadamente em ZIP com assinatura ad hoc para macOS e em DEB para Ubuntu 24.04 nas duas arquiteturas. O release também leva um `SHA256SUMS` com todos. As notas são geradas pelo GitHub a partir dos commits e PRs desde a tag anterior.

## Manutenção da documentação

Atualize a documentação na mesma PR que altera o comportamento. Registre as mudanças visíveis em `[Unreleased]` no [changelog](../CHANGELOG.md). Ao preparar a versão, confira os itens abaixo.

| Mudança | Onde revisar |
| --- | --- |
| Comandos, instalação e recuperação | [README](../README.md), [operação](operacao.md) e exemplos de terminal |
| Permissões, políticas e dados persistidos | [Segurança](../SECURITY.md), [workspaces](workspaces.md) e [workflows](workflows.md) |
| Sessões, mensagens, contratos e limites | [Arquitetura](architecture.md), [mapa dos crates](../crates/README.md) e schemas gerados |
| Versão de release | `Cargo.toml`, `Cargo.lock`, changelog, referência da arquitetura, escopo de segurança, versão fixada no README e exemplos deste guia |

Execute `python3 -B -m unittest discover -s scripts/tests -p test_docs.py` na raiz. A suíte local e o CI também executam essa verificação. Ela compara as referências da versão com o manifesto e verifica os destinos dos links locais em Markdown. Confira os exemplos com o binário da versão e revise as permissões descritas manualmente. A existência de um link não garante que a explicação esteja correta.

## Passo a passo

A branch `main` só recebe alterações por pull request.

1. A partir da `main` atualizada, crie uma branch de release (`git switch -c release/vX.Y.Z`), suba a versão em `Cargo.toml` (`[workspace.package] version`), rode `cargo build` para atualizar o `Cargo.lock` e atualize o `CHANGELOG.md` (mova os itens de `[Unreleased]` para `[X.Y.Z] - YYYY-MM-DD` e ajuste os links de comparação no rodapé).
2. Confira a [documentação](#manutenção-da-documentação). Rode `scripts/check.sh`, `scripts/linux/check.sh` e `scripts/check-sensitive.sh --all`. Para usar o Kiri no Linux, execute `CONTAINER=kiri scripts/check-resumido.sh linux`.
3. Faça o commit (`release: vX.Y.Z`), envie a branch, abra o pull request para `main`, espere o CI ficar verde e faça o merge.
4. Opcional, ensaio sem publicar: `gh workflow run release.yml --ref main` compila e empacota os quatro alvos; os pacotes ficam como artefatos do run (`gh run download <id>`).
5. Com a `main` local atualizada no commit do merge, crie e envie a tag: `git tag -a vX.Y.Z -m "Octryx vX.Y.Z" && git push origin vX.Y.Z`.
6. Acompanhe com `gh run watch`. O primeiro job confere que a tag bate com a versão do `Cargo.toml`; se não bater, nada é publicado.
7. Confira o commit da tag e o conteúdo publicado em [Releases](https://github.com/RogerFelipeNsk/octryx/releases). Verifique os quatro pacotes conforme o procedimento abaixo.

Se um runner ficar indisponível, verifique a causa em Actions. Para repetir apenas jobs com falha no mesmo commit, use `gh run rerun ID --failed`. Não mova uma tag publicada. Se a correção exigir outro commit, publique uma nova versão. Versões com hífen, como `0.5.0-rc.1`, saem como pré-release.

## Verificar uma versão publicada

Execute na raiz do clone com a tag anotada disponível localmente. O exemplo usa uma pasta temporária, o GitHub CLI autenticado e a versão 0.12.0. A troca de diretório acontece em um subshell.

```sh
(
  set -eu
  repo=RogerFelipeNsk/octryx
  tag=v0.12.0
  sha=$(git rev-parse "$tag^{commit}")
  tmp=$(mktemp -d)
  gh release download "$tag" -R "$repo" --dir "$tmp"
  cd "$tmp"
  shasum -a 256 -c SHA256SUMS
  for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu
  do
    file="octryx-$tag-$target.tar.gz"
    shasum -a 256 -c "$file.sha256"
    gh attestation verify "$file" -R "$repo" --source-digest "$sha" \
      --source-ref "refs/tags/$tag" --signer-workflow "$repo/.github/workflows/release.yml"
  done
  for file in *.zip *.deb
  do
    shasum -a 256 -c "$file.sha256"
    gh attestation verify "$file" -R "$repo" --source-digest "$sha" \
      --source-ref "refs/tags/$tag" --signer-workflow "$repo/.github/workflows/release.yml"
  done
)
```

O checksum detecta divergência de conteúdo. O atestado permite conferir a origem do build, a tag e o commit. Nenhum desses passos substitui a notarização da Apple.

## Testar o instalador sem publicar

Use o alvo nativo da máquina de teste. O script de empacotamento e o instalador precisam da mesma versão. Este exemplo usa o diretório de build padrão do Cargo e não altera a instalação atual.

```sh
(
  set -eu
  host=$(rustc -vV | sed -n 's/^host: //p')
  version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
  bin=$(mktemp -d)
  cargo build --release --locked -p octryx-cli -p octryxd
  scripts/release/package.sh "$host" "${CARGO_TARGET_DIR:-target}/release"
  OCTRYX_VERSION="$version" OCTRYX_INSTALL_DIR="$bin" OCTRYX_DOWNLOAD_URL="file://$PWD/dist" sh scripts/install.sh
  "$bin/octryx" --version
  "$bin/octryxd" --version
)
```

## Validar atualização e reversão publicadas

Use uma instalação descartável da versão anterior com suporte a `update` e um diretório de dados vazio. O teste abaixo usa a release estável mais recente. Execute depois de verificar os pacotes e confirme que a versão publicada é a mais recente. Ele exige GitHub CLI autenticada e suporte a links físicos.

```sh
(
  set -eu
  tmp=$(mktemp -d)
  previous=$(sed -n 's/^## \[\([0-9.]*\)\] - .*/\1/p' CHANGELOG.md | sed -n '2p')
  test -n "$previous"
  OCTRYX_VERSION="$previous" OCTRYX_INSTALL_DIR="$tmp/bin" sh scripts/install.sh
  cli() { "$tmp/bin/octryx" --data-dir "$tmp/data" --json "$@"; }
  cli update --check
  cli update
  "$tmp/bin/octryx" --version
  "$tmp/bin/octryxd" --version
  cli rollback
  "$tmp/bin/octryx" --version
  cli update
  cli update --check
)
```

Confira se o primeiro teste encontra a nova versão, se a reversão restaura a anterior e se o último teste retorna `available=false`. Mantenha a instalação principal intacta durante o ensaio. Uma sessão aberta no daemon principal impede a atualização dessa instalação.

## Limites

- Binários do macOS sem assinatura nem notarização (veja o README).
- O pacote `.deb` distribui o Desktop. A CLI e o daemon usam o instalador. Sem Homebrew ou `cargo binstall` por enquanto.
