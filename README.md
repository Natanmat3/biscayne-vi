# Biscayne

> **Fork pessoal, 100% offline e otimizado para GPUs de baixa VRAM (4 GB+) baseado no código aberto VODKA Continued (GPL-3.0).**
>
> *Personal, 100% offline-hardened, low-VRAM optimized D3D12 runtime & desktop launcher fork built on VODKA Continued (GPL-3.0).*

---

## Aviso Legal e de Distribuição / Legal Notice

- **Este repositório contém exclusivamente código-fonte aberto (GPL-3.0).**
- **NÃO contém** arquivos de jogo (`.rpf`, executáveis de console, assets), chaves, saves nem DLLs proprietárias (`nvngx_dlss*.dll`, `libxess*.dll`, Agility SDK redistributables, etc.).
- O usuário deve fornecer sua própria cópia legal dos arquivos necessários.
- O Biscayne é distribuído sob a licença **GNU General Public License v3.0** (`LICENSE`), mantendo integralmente os créditos e atribuições dos autores originais em [`CREDITS.md`](CREDITS.md).

---

## Download e Instalação Rápida (Windows x64)

Acesse a aba **[Releases](https://github.com/Natanmat3/biscayne-vi/releases/latest)** e baixe o instalador executável:

1. Baixe **`Biscayne-Setup-v2.0.0-win64.exe`** (ou o arquivo portátil `Biscayne-v2.0.0-win64-portable.zip`) e confira o hash em `SHA256SUMS.txt`.
2. Execute **`Biscayne-Setup-v2.0.0-win64.exe`** com dois cliques.
   - Instala automaticamente o **Launcher Biscayne v2.0** (layout Command Deck com menu lateral fixo + dashboard Bento), o **Core Pass 24 Offline** (`vodka-continued.exe`), os **184 arquivos open-source de `shader-replace/`**, licenças (`GPL-3.0`, `CREDITS.md`) e o guia `LOGGING.md` em `%LOCALAPPDATA%\VODKA`.
   - **Preserva** seus saves, `settings.ini`, `launcher-config.json`, runtimes e mods já existentes, e faz **backup automático** dos executáveis anteriores em `backup-before-biscayne-<data>/`.
   - Cria atalhos **Biscayne** na Área de Trabalho e no Menu Iniciar.
   - **100% offline e auditável:** o código-fonte completo do instalador está em [`installer/`](installer/) e possui zero imports de rede (`PE_NET_IMPORTS=[]`).
3. Opções avançadas de linha de comando do instalador:
   ```powershell
   .\Biscayne-Setup-v2.0.0-win64.exe --dir "D:\MeuBiscayne"   # pasta personalizada
   .\Biscayne-Setup-v2.0.0-win64.exe --silent --no-shortcuts  # instalação silenciosa
   .\Biscayne-Setup-v2.0.0-win64.exe --verify-only            # valida SHA-256 interno sem extrair
   ```

> **Primeira instalação?** Depois de abrir o Biscayne, aponte a pasta do jogo em **Configurações → Launcher → Pastas** e coloque seus runtimes D3D12/upscaler na pasta de instalação (o instalador nunca distribui DLLs proprietárias).

---

## O que muda no Biscayne

### 1. Nova Identidade e Interface — Command Deck v2.0 (Launcher Desktop)
- **Layout Command Deck próprio (Biscayne v2.0):** menu lateral esquerdo fixo (`224 px`, recolhe automaticamente para `68 px` em janelas compactas) com ícones em todas as abas (`Jogar`, `Configurações`, `Saves`, `Mods`, `Sistema`), indicador deslizante vertical, barra superior fina de `40 px`, dashboard inicial em **Bento** (painel de lançamento + faixa de telemetria Hardware/Tela/Shaders/VRAM + barra de ações rápidas) e geometria técnica uniforme de `8–12 px` em toda a interface.
- **Paleta Biscayne:** ardósia marinha `#0c1117` + âmbar quente `#f09a36`, ícone geométrico próprio e tipografia numérica tabular (`tabular-nums`) — validada com contraste WCAG AA (`>= 4.5:1`) em todos os 6 temas e **0 alertas** no auditor visual `impeccable`.
- **100% Offline por padrão**: nenhuma telemetria remota, nenhum auto-updater externo, nenhum envio automático de crash reports e bloqueio rígido de URLs externas no launcher (verificável por tabela de imports PE: zero DLLs de rede nos executáveis finais).
- **Compatibilidade total de dados**: preserva o diretório de configuração existente (`%APPDATA%\app.skuza.vodka`) para que saves, `settings.ini`, `launcher-config.json` e o cache de shaders continuem funcionando sem migração destrutiva.
- **Exportação de Diagnóstico em 1 Clique (`.zip` Redigido)**: botão **Exportar logs** no cabeçalho superior, em **Sistema → Logs**, **Sistema → Saúde** e no **Cartão de Crash**, gerando automaticamente um pacote `.zip` pronto para compartilhar em Issues do GitHub.

### 2. Otimizações do Runtime (Passes 12 a 24 — Foco em 4 GB VRAM & `znver3`)
- **Orçamento de VRAM e memória RAM honesto**: ajuste dinâmico para placas de 4–8 GB, liberação agressiva de buffers ociosos, remoção de cópias redundantes em `DirectStorage` e `XeFG zero-copy`, e controle de pressão de paginação/RAM.
- **Frame pacing e CPU (`znver3` / Ryzen 6000+)**: otimizações no pipeline de desenho (vertex binding bitmask, decode vetorial de áudio XMA, redução de contenção de streaming, `fedscatter` 2-bucket e correções de stalls em interiores).
- **Upscaling e Frame Generation**: compatibilidade mantida para **DLSS (incluindo caminho INT8 em Ampere/RTX 30)** e **XeSS / XeFG** sem sacrificar a qualidade visual ou iluminação de interiores.
- **Chave de shader preservada**: o núcleo mantém integridade com a tabela oficial de shaders (`crates/larp-shader`) para não invalidar caches pré-compilados.

---

## Como Coletar e Enviar Logs (Resumo Rápido)

> **Guia completo (PT-BR e EN):** leia [`docs/LOGGING.md`](docs/LOGGING.md) para detalhes técnicos, flags avançadas (`LARP_LOG_HITCH_DETAIL=1`), diagnóstico de GPU (`0x887A0005/0006`) e checklist de privacidade.

### Passo a passo dentro do app Biscayne (Recomendado — 1 Clique)

1. **Reproduza o problema em uma sessão limpa**: jogue por **2 a 5 minutos** na cena onde ocorre o travamento ou queda de FPS (evite trocar de monitor no meio da sessão).
2. **Exporte o pacote `.zip` redigido** por qualquer um destes 3 caminhos no Biscayne:
   - **Atalho rápido:** clique em **Exportar logs** no canto superior direito da barra do app.
   - **Aba de logs:** vá em **Sistema → Logs** e clique em **Exportar .zip (Redigido)**.
   - **Aba de saúde / Crash:** vá em **Sistema → Saúde** (cartão *Precisa de ajuda?*) ou no próprio **Cartão de Crash** e clique em **Exportar .zip (Redigido)**.
3. O Biscayne cria o arquivo `biscayne-diagnostics-YYYYMMDD-HHMMSSZ.zip` dentro da pasta de logs e **abre o Windows Explorer já com o arquivo selecionado**.
4. **Anexe esse `.zip` na Issue do GitHub** usando o formulário [Bug, crash ou queda de FPS](https://github.com/Natanmat3/biscayne-vi/issues/new?template=bug_report.yml).

### O que vem dentro do `.zip` (e o que é ocultado)

| Arquivo no `.zip` | Conteúdo |
| --- | --- |
| `00-summary.txt` | Versão/Build, GPU, VRAM, driver, RAM, CPU, **monitores conectados (só resolução)**, **flags `LARP_*` ativas**, `configFit`, escolhas de launch e tentativas |
| `01-last-session.log` | **Última sessão completa do `launcher.log` em disco** (cabeçalho de inicialização + até 2 MiB finais — funciona mesmo após fechar o app ou abrir via `.bat`/CLI) |
| `02-live-console.log` | Buffer ao vivo da sessão atual (Launcher / Jogo / Shaders) |
| `03-settings-overrides.json` | Apenas configurações de jogo validadas por allow-list (`settings.ini`) |
| `04-dlss-int8.log` | *(Opcional)* Log do wrapper `dlssg_sm86.log` se existir na pasta do core |
| `README-SHARE.txt` | Resumo de privacidade e link direto para abrir a Issue |

**Privacidade automática:** o redator do Biscayne mascara automaticamente caminhos pessoais (`<GAME>`, `<DATA>`, `<CACHE>`, `<APP>`), nome de usuário do Windows, endereços IPv4/IPv6, nomes/IDs de monitores e qualquer variável de ambiente fora da allow-list.

### Alternativa Manual (se o app não abrir)

Abra manualmente no Windows Explorer:
- **Log principal:** `%APPDATA%\app.skuza.vodka\logs\launcher.log` (e `launcher.log.1` se rotacionado)
- **Registro de crash do jogo:** `%APPDATA%\app.skuza.vodka\data\7952987A\crashes.log`
- **Log DLSS INT8 (se usar):** `<pasta_do_core>\dlss-int8\dlssg_sm86.log`

> ⚠️ Ao pegar arquivos **manualmente** fora do botão *Exportar .zip (Redigido)*, revise antes de publicar para remover seu nome de usuário (`C:\Users\<seu_nome>`) e nunca envie arquivos do jogo, saves ou dumps `.dmp`.

---

## Como Compilar a partir do Código-Fonte (Windows)

### Pré-requisitos
- **Rust** (toolchain definida em `rust-toolchain.toml`)
- **Node.js 20+** e **npm** (para o frontend do launcher Tauri)
- **Visual Studio Build Tools (MSVC)** + Windows SDK

### 1. Compilar o Frontend do Launcher
```powershell
cd launcher
npm install
npm run build
```

### 2. Compilar o Binário do Launcher Biscayne (Offline)
Defina o `VODKA_BUILD_ID` igual ao do core compilado para evitar alerta de incompatibilidade de shaders:
```powershell
cd launcher\src-tauri
$env:VODKA_BUILD_ID = "529538103050-20261226033000"
cargo build --release --offline
# Saída: launcher\src-tauri\target\release\larp-launcher.exe
```

### 3. Compilar o Core (Runtime D3D12)
```powershell
# Na raiz do repositório
$env:VODKA_BUILD_ID = "529538103050-20261226033000"
cargo build --release --bin larp
```

### 4. Rodar Testes Automatizados
```powershell
# Testes do frontend (contraste WCAG, logs, navegação, UI)
cd launcher
node --test tests/theme-contrast.test.mjs tests/logs.test.mjs tests/system-and-logs.test.mjs tests/ui.test.mjs tests/navigation.test.mjs

# Testes do backend Rust (redação, ZIP de diagnóstico, topologia de monitores)
cd src-tauri
$env:VODKA_BUILD_ID = "529538103050-20261226033000"
cargo test --offline diagnostics::tests
```

---

## Créditos e Licença

Este projeto é um fork em código aberto sob **GNU GPL-3.0**. Veja [`CREDITS.md`](CREDITS.md) para a lista completa de projetos upstream (`VODKA`, `VODKA Continued`, contribuições da comunidade e bibliotecas de terceiros) e [`LICENSE`](LICENSE) para os termos integrais da licença.
