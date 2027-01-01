# Guia Completo de Logs e Diagnóstico — Biscayne

> Este documento explica **por que os logs padrão anteriores não eram suficientes**, **como coletar o log perfeito dentro do Biscayne** e **quais boas práticas seguir** ao compartilhar relatórios no GitHub.

---

## 1. Os logs padrão originais eram suficientes?

**Não — na auditoria técnica encontramos 5 lacunas importantes no sistema de log original**, que foram corrigidas no **Biscayne**:

| # | Limitação encontrada no launcher original | Como o Biscayne resolveu |
| :-: | --- | --- |
| 1 | **Perda do cabeçalho de boot**: *Copiar diagnóstico* guardava só 40–100 linhas em RAM; após ~2 min de gameplay ou um stutter longo, desapareciam `vram_mib`, `NVAPI`, `zero_copy` e `settings.ini`. | O novo exportador preserva separadamente **até 250 linhas de cabeçalho de inicialização + até 2 MiB finais** da sessão. |
| 2 | **Cego para execuções fora da GUI (`.bat` / CLI)** ou após reiniciar o launcher: exibia `Attempts: 0` e aba `Game` vazia mesmo com o log gravado em disco. | O Biscayne lê automaticamente a **última sessão real do `logs/launcher.log` em disco** (tanto no `.zip` quanto como fallback em *Copiar diagnóstico*). |
| 3 | **Omitia variáveis `LARP_*` / `VODKA_*` ativas**: flags como `LARP_STREAM_BUDGET_MB`, `LARP_DRIVER_CORES`, `LARP_DLSS_INT8` ou `LARP_XEFG_ZERO_COPY` não apareciam no relatório, dificultando reproduzir regressões. | Incluída seção **`Active env overrides:`** baseada em allow-list segura (nunca expõe segredos ou variáveis arbitrárias do Windows). |
| 4 | **Omitia topologia de monitores**: em notebooks híbridos (Optimus / sem MUX), jogar na Tela 1 (interna) vs Tela 2 (HDMI externo) altera orçamento de VRAM (~600 MiB) e latência de cópia cross-GPU. | Incluída seção **`Displays connected:`** apenas com quantidade, resoluções físicas e marcador `[primary]` (sem nomes/IDs privados de monitor). |
| 5 | **Sem pacote pronto para compartilhar**: o usuário precisava garimpar `launcher.log`, `dlssg_sm86.log` e sanitizar caminhos manualmente antes de postar no GitHub. | Adicionado o botão **Exportar .zip (Redigido)** em 1 clique, gerando pacote completo já sanitizado e abrindo a pasta no Explorer. |

---

## 2. Como pegar o log dentro do app Biscayne (Passo a Passo)

### Método A — Exportar `.zip` Redigido (Recomendado para GitHub Issues)

Você pode acionar o exportador por **4 lugares** na interface do Biscayne:

1. **Barra superior (qualquer aba):** clique em **Exportar logs** (canto superior direito).
2. **Aba de Logs:** clique em **Sistema** → sub-aba **Logs** → clique no botão âmbar **Exportar .zip (Redigido)** no topo da tela.
3. **Aba de Saúde:** clique em **Sistema** → sub-aba **Saúde** → no cartão lateral **Precisa de ajuda?**, clique em **Exportar .zip (Redigido)**.
4. **Após um Crash:** no **Cartão de Crash** exibido automaticamente, clique em **Exportar .zip (Redigido)**.

**O que acontece ao clicar:**
- O Biscayne gera `%APPDATA%\app.skuza.vodka\logs\biscayne-diagnostics-YYYYMMDD-HHMMSSZ.zip`.
- Um aviso no rodapé confirma o nome do arquivo e quantos arquivos foram incluídos.
- O **Windows Explorer abre automaticamente** com o arquivo `.zip` selecionado — basta arrastar e soltar na Issue do GitHub!

#### Estrutura interna do `.zip`

```text
biscayne-diagnostics-20270101-170000Z.zip
├── 00-summary.txt              # Hardware, driver, monitores, flags LARP_*, configFit, tentativas
├── 01-last-session.log         # Última sessão isolada do launcher.log (cabeçalho + até 2 MiB finais)
├── 02-live-console.log         # Buffer ao vivo retido no console do launcher (Launcher/Game/Shaders)
├── 03-settings-overrides.json  # Configurações válidas do jogo (allow-list do settings.ini)
├── 04-dlss-int8.log            # (Se existir) Últimos 256 KiB redigidos de dlssg_sm86.log
└── README-SHARE.txt            # Checklist de privacidade e link da Issue
```

---

### Método B — Copiar Diagnóstico em Texto (Rápido para comentários curtos)

1. Vá em **Sistema → Logs** (ou **Sistema → Saúde**).
2. Clique em **Copiar diagnóstico**.
3. Cole (`Ctrl+V`) diretamente em um comentário ou bloco de código no GitHub.
   - *Nota:* é limitado a 60 KiB e traz um resumo + trecho final; para problemas complexos de desempenho ou crash longo, prefira sempre o **Método A (`.zip`)**.

---

### Método C — Abrir a Pasta de Logs Manualmente (ou se o launcher não abrir)

- **Pelo app:** **Sistema → Logs → Abrir pasta de logs**.
- **Pelo Windows (`Win + R`):** cole o caminho abaixo e aperte `Enter`:
  ```text
  %APPDATA%\app.skuza.vodka\logs
  ```
- **Arquivos relevantes:**
  - `launcher.log` — log principal da sessão mais recente (rotaciona para `launcher.log.1` acima de 5 MiB).
  - `%APPDATA%\app.skuza.vodka\data\7952987A\crashes.log` — registro nativo de exceção/crash do jogo.
  - `<pasta_do_core>\dlss-int8\dlssg_sm86.log` — log do wrapper INT8 (apenas se usar DLSS INT8).

> ⚠️ **Atenção no Método C:** arquivos brutos da pasta contêm caminhos reais do seu PC (`C:\Users\<usuario>\...`). Sempre passe o olho e apague caminhos pessoais antes de enviar, ou use o **Método A** que redige tudo automaticamente.

---

## 3. Como gerar o MELHOR log possível (Boas Práticas)

Seguir estes cuidados reduz drasticamente o tempo para encontrar a causa raiz:

### Para quedas de FPS, engasgos (stutter) ou problemas de VRAM
1. **Feche apps pesados em segundo plano** antes do teste (ou anote se navegador/OBS/Discord estavam abertos).
2. **Mantenha o mesmo monitor durante toda a run**: não comece no monitor externo HDMI e arraste para a tela do notebook no meio do teste (ou informe claramente se o bug é justamente na troca de tela).
3. **Jogue de 2 a 5 minutos** na área problemática (ex.: interior específico ou dirigindo em alta velocidade). Sessões de 10 segundos não mostram pressão real de streaming/VRAM.
4. **Ative telemetria detalhada de hitch** se quiser um diagnóstico cirúrgico de micro-travamentos — feche o Biscayne e abra via PowerShell:
   ```powershell
   $env:LARP_LOG_HITCH_DETAIL = '1'
   .\vodka-continued-launcher.exe
   ```
   *(Opcional: adicione `$env:LARP_LOG_THREAD_CPU = '1'` e deixe o overlay **F9** expandido para registrar qual thread de CPU saturava durante o stutter.)*
5. **Feche o jogo normalmente** e clique em **Exportar .zip (Redigido)** antes de abrir outra sessão.

### Para travamentos de GPU (`0x887A0005` / `0x887A0006` / Device Removed / Hung)
1. Antes de reproduzir, vá em **Configurações → Avançado** e ative **Diagnóstico de falha da GPU** (*GPU Crash Diagnostics*).
2. Reproduza o travamento.
3. Clique em **Exportar .zip (Redigido)** — o cabeçalho e o fim do `01-last-session.log` registrarão qual etapa de renderização/compute estava em voo no momento do TDR.
4. Desative *Diagnóstico de falha da GPU* depois dos testes para não ter overhead extra no uso diário.

### Para crashes nativos (`0xC0000005` / `0xC0000409`)
1. Primeiro faça **1 teste rápido com mods nativos desativados** (**Mods → desativar Mods nativos**) para isolar se o erro é do runtime ou de um plugin `.asi`/`.dll`.
2. Exporte o `.zip` redigido e, se existir, inclua também o trecho final (redigido) de `%APPDATA%\app.skuza.vodka\data\7952987A\crashes.log`.

---

## 4. Checklist de Privacidade e Segurança

O redator automático do Biscayne (`launcher/src-tauri/src/diagnostics/redact.rs`) **sempre remove**:
- Pastas do jogo, dados, cache e app → substituídas por `<GAME>`, `<DATA>`, `<CACHE>`, `<APP>`
- Nome de usuário do Windows em caminhos (`C:\Users\<nome>`)
- Endereços de rede IPv4 e IPv6 (`<ADDRESS>`)
- Nomes de modelos de monitor e Device IDs (`\\?\DISPLAY#...`)
- Variáveis de ambiente fora da allow-list técnica (`LARP_*`, `RUST_LOG`, `VODKA_PROFILE`)

**Nunca anexe em Issues públicas:**
- Arquivos de jogo (`.rpf`, `.exe`, assets)
- DLLs proprietárias (`nvngx_dlss.dll`, `nvngx_dlssg.dll`, `libxess.dll`, `libxell.dll`, `libxess_fg.dll`)
- Arquivos de save completos ou memory dumps `.dmp` sem sanitização
