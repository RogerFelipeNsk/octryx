# Octryx Desktop

Na 0.11 alpha, abra **Esteira** para consultar dependências, reservas, worktrees e provas de revisão. Consulte o [roteiro da 0.11](../../docs/esteira/ondas/0.11.md).

Na 0.10 alpha, a aba **Tarefas** permite importar de um conector ou criar localmente, validar, delegar e confirmar mudanças de status. Consulte `docs/esteira/ondas/0.10.md` e `connectors/README.md`.

Desde a 0.9, selecione um projeto em **Configurações** para abrir **Prontidão do projeto**. Veja o [roteiro da 0.9](../../docs/esteira/ondas/0.9.md). Os exemplos de pacotes abaixo usam a candidata 0.8.

A janela Tauri 2 usa React e TypeScript. A CLI e a janela compartilham o cliente Rust e consultam o mesmo daemon por socket Unix. A ponte aceita acompanhamento, revisão de pedidos, operações sobre pausas, configuração e início automático. A CLI continua independente do ambiente gráfico.

## Abrir

Instale o aplicativo e os binários de linha de comando da mesma versão. O pacote gráfico funciona sem a CLI, mas precisa de um `octryxd` em execução para acompanhar projetos. A janela não inicia nem encerra o daemon. Sem conexão, mostra o diagnóstico e tenta novamente com intervalos de 2 a 30 segundos.

- **macOS ARM64** — descompacte o ZIP e copie `Octryx.app` para Aplicativos. A assinatura ad hoc da candidata serve para validação local. Não há notarização Apple.
- **Debian e Ubuntu** — use `sudo apt install ./octryx-desktop-0.8.0-rc.1-arm64-release.deb` ou o pacote `amd64` correspondente. Abra pelo menu de aplicativos ou com `octryx-desktop`. No Debian, a versão instalada aparece como `0.8.0~rc.1`.

Para testar em paralelo com uma versão anterior, use um diretório novo. Com os binários da candidata no PATH, execute em dois terminais, repetindo o mesmo valor de `OCTRYX_DATA_DIR` nos dois.

```sh
export OCTRYX_DATA_DIR="$HOME/.octryx-rc1"
octryxd
```

```sh
export OCTRYX_DATA_DIR="$HOME/.octryx-rc1"
octryx monitor --once
# Linux
octryx-desktop
# macOS, ajuste o caminho ao nome instalado
"$HOME/Applications/Octryx 0.8 RC1.app/Contents/MacOS/octryx-desktop"
```

O Finder e o início automático podem usar a base padrão. O diretório de dados separa sessões, banco e socket. A configuração global continua no HOME e a local em cada projeto. Para um ensaio totalmente descartável use o piloto abaixo. Ao recriar uma base experimental vazia, mantenha a anterior preservada e cadastre novas execuções. Não copie o banco aberto nem apague uma base com sessões ou checkpoints pendentes.

## Operar

- **Fila** reúne intervenções. Zero é esperado quando nenhuma sessão precisa de ação, mesmo com equipes ativas e pausas. Abra o detalhe, confira projeto, sessão, regra, alvo e comando. Escolha a decisão e confirme em etapa separada. Uma aprovação registra a autorização. Confira a execução na sessão.
- **Equipe** mostra o trabalho por projeto, agente, modelo quando informado e tarefa. Use a pasta completa para distinguir projetos homônimos.
- **Pausadas** permite revisar, retomar ou encerrar uma execução por vez. Encerrar é definitivo e pode remover checkpoints e worktrees elegíveis. Para seleção em lote use a [central de terminal](../../docs/central.md).
- **Histórico** separa as execuções encerradas das decisões desta janela. Se outra interface resolver um pedido aberto, feche o diálogo desatualizado. Se a resposta se perder, confira o estado atualizado antes de agir.
- **Configurações** permite revisar a origem e editar workers simultâneos e minutos por rodada. Selecione um projeto para editar o arquivo local. Em caso de conflito, recarregue os valores. Notificações e início com o sistema são opcionais. O aviso abre a fila. Sem bandeja ou permissão de notificação, use a janela ou `octryx monitor --bell`.

## Compilar e conferir

Na raiz do repositório, `scripts/check-desktop.sh` executa a sequência abaixo. Para incluir as medições de carga, use `OCTRYX_BENCH=1 scripts/check-desktop.sh`.

Use Rust com edição 2024, Node 24, npm e Chrome para os testes de interface. No macOS instale as ferramentas de linha de comando do Xcode. No Debian use ferramentas de compilação, pkg-config, libwebkit2gtk-4.1-dev, libayatana-appindicator3-dev, libdbus-1-dev e librsvg2-dev.

```sh
cargo build --locked -p octryx-cli -p octryxd
cd apps/desktop
npm ci
npm test
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo build --locked --manifest-path src-tauri/Cargo.toml
python3 smoke.py
OCTRYX_BENCH=1 node tests/board.mjs
```

Use `npm run desktop` para abrir em desenvolvimento. Para empacotar no macOS rode `npm run tauri -- build --bundles app --ci` e, para assinatura local, `codesign --force --sign - src-tauri/target/release/bundle/macos/Octryx.app`. No Linux rode `sh package-deb.sh` após o build da interface. O pacote fica em `dist/`.

O teste de conexão usa um socket temporário. Em Linux sem tela use `dbus-run-session -- xvfb-run -a python3 smoke.py`. Os testes de interface simulam IPC. O piloto usa clones locais descartáveis, daemon real e cliente de IA simulado. A partir de `apps/desktop`, execute com dois repositórios Git autorizados.

```sh
python3 -B tests/pilot.py src-tauri/target/debug/octryx-desktop ../.. /caminho/outro-repo
```

Consulte os [resultados e limites por plataforma](../../docs/esteira/ondas/0.8.md).
