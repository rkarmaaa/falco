<p align="center">
  <img src="assets/brand/png/falco-256.png" width="112" alt="Falco" />
</p>

<h1 align="center">Falco</h1>

<p align="center">
  <strong>Gioca con gli amici. Veloce come un falco.</strong><br/>
  Streaming di gioco tra amici, senza server di mezzo.<br/>
  Un'app leggera per Windows 11 e macOS che unisce <a href="https://github.com/LizardByte/Sunshine">Sunshine</a>, <a href="https://github.com/moonlight-stream/moonlight-qt">Moonlight</a> e <a href="https://tailscale.com">Tailscale</a>.
</p>

<p align="center">
  <a href="LICENSE"><img alt="Licenza GPL-3.0" src="https://img.shields.io/badge/licenza-GPL--3.0-32409A"></a>
  <img alt="Versione 1.0.0-rc.1" src="https://img.shields.io/badge/versione-1.0.0--rc.1-32409A">
</p>

---

## Cos'è

Falco è un orchestratore: configura e avvia motori di streaming maturi (Sunshine come host, Moonlight come client) e usa Tailscale come rete privata cifrata. Sopra aggiunge quello che manca per giocare tra amici come su Parsec: **profili, lista amici, inviti con un link e permessi parziali** (chi può usare controller, tastiera, mouse).

- **Un'unica app**: scarichi solo Falco, crei il profilo, inviti un amico e giocate. Niente da installare o configurare a mano: motori e rete arrivano con Falco.
- **Zero overhead in gioco**: durante lo streaming la finestra di Falco non esiste; resta solo un demone da pochi MB.
- **Nessun server nostro**: i dati tra amici viaggiano peer-to-peer dentro la tailnet.
- **Sicuro per costruzione**: nessuna porta esposta su Internet, ogni messaggio tra amici è firmato, i permessi si applicano sull'host.

> [!NOTE]
> **1.0.0-rc.1**: tutte le milestone M0–M6 sono implementate. Mancano le prove su hardware reale, la firma del codice e la rifinitura grafica: vedi [TODO.md](TODO.md).

## Documentazione

| Documento | Contenuto |
| --- | --- |
| [docs/falco-spec.md](docs/falco-spec.md) | **Specifica completa**, fonte di verità: architettura, protocolli, sicurezza, roadmap |
| [DESIGN_SYSTEM.md](DESIGN_SYSTEM.md) | Colori, tipografia, componenti, regole SCSS |
| [TODO.md](TODO.md) | Stato delle milestone e lavoro aperto |
| [docs/ipc.md](docs/ipc.md) | Contratto JSON-RPC tra core e UI |
| [docs/adr/](docs/adr/) | Decisioni di architettura (ADR) |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Convenzioni, commit, fork dei motori |
| [SECURITY.md](SECURITY.md) | Come segnalare una vulnerabilità |

## Architettura in breve

```mermaid
flowchart LR
  UI["falco-ui<br/>Tauri 2 + Vue 3<br/>(solo a finestra aperta)"] -- "JSON-RPC<br/>named pipe / socket" --> CORE["falco-core<br/>Rust, tray"]
  CORE --> SUN["falco-sunshine<br/>(host)"]
  CORE --> MOON["falco-moonlight<br/>(ospite)"]
  CORE --> TS["Tailscale CLI"]
  CORE <-. "presenza FPP<br/>via tailnet" .-> FRIEND["core di un amico"]
```

## Struttura del repository

```text
apps/
  core/             demone Rust: tray, IPC, host e ospite, presenza, inviti, permessi, aggiornamenti
  ui/               Tauri 2 + Vue 3 + SCSS, avviata su richiesta
crates/
  falco-proto/      identità Ed25519, profili firmati, permessi, inviti, FPP, schema IPC
  falco-net/        Tailscale, LAN (mDNS), diagnostica e Dottore di rete
  falco-store/      config.toml validato, schema delle impostazioni, SQLite con migrazioni
  falco-engines/    sunshine.conf e API REST, argomenti e stato di Moonlight, processi
assets/brand/       logo in SVG, PNG, ICO e ICNS
engines/            fork di Sunshine e Moonlight (submodule, da aggiungere)
packaging/          hook dell'installer Windows, plist e entitlements macOS
docs/               specifica, ADR, contratto IPC
scripts/            pacchetto, motori, prove end-to-end, rpc, sync dei fork
```

## Sviluppo

Requisiti: Rust stable (1.85+), Node.js 20+, su Windows i Build Tools di Visual Studio con il carico «Sviluppo di applicazioni desktop C++» e WebView2 (già presente in Windows 11). Tailscale serve per le funzioni di rete.

```bash
npm --prefix apps/ui install
```

Test e controlli:

```bash
cargo test --workspace
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

```bash
npm --prefix apps/ui run typecheck && npm --prefix apps/ui test
```

Motori in sviluppo: copia Sunshine e Moonlight installati accanto ai binari, con lo stesso layout del pacchetto finale.

```bash
powershell -File scripts/stage-engines.ps1
```

Avvio in sviluppo: prima il core (icona nel tray), poi la finestra.

```bash
cargo run -p falco-core
```

```bash
cd apps/ui && npx tauri dev
```

Solo interfaccia nel browser, con un core simulato:

```bash
npm --prefix apps/ui run dev
```

Con il core avviato:

- `node scripts/rpc.mjs <metodo> [json]` chiama un metodo dell'IPC;
- `node scripts/e2e-loopback.mjs [porta]` prova host e ospite su un solo PC;
- `node scripts/e2e-friends.mjs [porta]` prova inviti, presenza, permessi e Dottore di rete con due istanze (la seconda con `FALCO_INSTANCE=b`);
- `falco-core bench 60 tray` misura RAM e CPU (§10).

## Pacchetto e rilascio

Installer per Windows (core, interfaccia, motori e regole firewall in un solo file):

```bash
powershell -File scripts/package.ps1
```

Un tag `beta-X.Y.Z` o `vX.Y.Z` avvia [release.yml](.github/workflows/release.yml): pacchetti firmati per l'aggiornamento automatico e `latest.json` su GitHub Releases.

## Licenza

Falco è software libero sotto licenza [GPL-3.0](LICENSE), come Sunshine e Moonlight da cui deriva. La rete è Tailscale, preparata da Falco in automatico: su Windows il client ufficiale, su macOS il suo servizio open source (BSD-3) incluso nel pacchetto. Nome, logo e icone sono originali.
