# Instruções para agentes

**Loveseat** (repositório `CatTubeLite`) é um fork leve do CatTube (Rust + `egui` + `mpv`/OSD Lua) otimizado para TV boxes Linux ARM64 com hardware limitado (1–2 GiB de RAM, GPU Mali-450), mantendo compatibilidade com desktops Linux.

Commits, pull requests, mensagens da interface e respostas devem ser em português do Brasil (pt-BR).

## Decisões de produto e arquitetura (manter salvo pedido em contrário)

- **Nome e marca:** o nome visível é **Loveseat** e a marca é o sofá de dois lugares vermelho. O comando `cattube`, as pastas `~/.config/cattube` e `~/.local/share/cattube`, as variáveis `CATTUBE_*` e o id `io.github.coderastic.CatTube` não mudam, para preservar instalações, dados e a integração com a CatosTV. Ao alterar `packaging/io.github.coderastic.CatTube.svg`, gere de novo `assets/loveseat-mark.png` (102×80, recorte `5 38 246 193`). Manter o crédito ao CatTube.
- **Sem marca do YouTube no repositório:** o nome "YouTube" e seu logo só entram em builds locais via `CATTUBE_NAME` / `CATTUBE_LOGO`. Nunca commitar branding do YouTube.
- **Escopo enxuto:** sem recursos ligados a conta do YouTube ou celular (login, comentários, chat ao vivo, contagem de dislikes, controle pelo celular) e sem suporte a árabe.
- **UI simples e consistente:** um único spinner de arco simples em todo o app; tela preta de carregamento imediata ao pressionar OK; uma única barra de progresso para qualquer seek (sem botões `-10 s` / `+10 s`).
- **Teclas no player:** o `mpv` roda com `--no-input-default-bindings` para que apenas as teclas do CatTube atuem (`assets/cattube-input.conf` serve de fallback). Preservar scripts de usuário do `mpv`.
- **Renderer e decodificação:** OpenGL (`glow`) é o padrão; `wgpu`/Vulkan é opt-in (`--features wgpu`, `CATTUBE_WGPU=1`). Precedência de `hwdec`: `CATTUBE_HWDEC` → `hwdec=` do `mpv.conf` → `auto-safe` em `low_power`.
- **Transmissões ao vivo:** nunca salvar nem retomar posição de reprodução.
- **Animações a 60 fps inclusive em `low_power`:** não desligar animações para economizar CPU; em vez disso, reduzir geometria, overdraw ou trabalho redundante.
- **Sem `mpv` pré-aquecido:** já foi medido e rejeitado pelo custo de RAM em aparelhos de 1 GiB.

## Validação

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features wgpu -- -D warnings
cargo test
```

- Ao editar `assets/cattube-osd.lua` ou `assets/cattube-input.conf`, valide o carregamento no `mpv` com `--no-config --vo=null --ao=null --input-conf=assets/cattube-input.conf --script=assets/cattube-osd.lua`.
- Prefira compilar no `target/` do próprio repositório (evite usar `/tmp` quando for `tmpfs` pequeno). Para tarefas concorrentes, trabalhe em worktree dedicado.
