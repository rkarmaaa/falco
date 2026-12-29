# ADR 0021 — Pacchetto leggero

- Stato: accettato. Pulizia dell'installer provata in una cartella di prova; da provare un aggiornamento vero
- Data: 2026-12-29

## Contesto

Falco per Windows occupava 217 MB. Core e interfaccia ne pesano 17: il resto sono i motori, copiati
interi, con dati di debug, strumenti e librerie mai usati. Un aggiornamento inoltre sovrascriveva i
file senza togliere quelli spariti dal pacchetto, e lasciava il suo installer (59 MB) nei dati.

## Decisione

- **Sunshine**: `build-sunshine.sh` toglie i dati di debug (circa 30 MB) e li salva in
  `sunshine.debug`, che la CI conserva 90 giorni per leggere i crash. Per una versione pubblicata
  va scaricato prima della scadenza.
- **Motori**: `stage-engines.ps1` toglie le parti in `$unused`. Moonlight usa lo stile Material:
  Basic resta perché Material ci si appoggia. Se un nome della lista manca, la build si ferma.
- **Limite**: 150 MB per i motori, controllato a ogni pacchetto.
- **Aggiornamento**: l'installer cancella `engines\` e la riscrive da zero. Lì non ci sono dati
  dell'utente. L'installer di ViGEmBus si toglie dopo l'uso.
- **Pacchetto scaricato**: il core elimina quello dell'aggiornamento precedente poco dopo l'avvio.

## Alternative scartate

- Riscrivere il core: pesa 11 MB, non è lì il problema.
- UPX: gli antivirus segnalano spesso gli eseguibili compressi così, e ogni avvio è più lento.
- Un client nostro senza Qt al posto di Moonlight: possibile, ma è un progetto a sé.

## Conseguenze

- Moonlight mostra in inglese i pochi testi propri di Qt; Falco non usa quell'interfaccia.
- Se l'installazione si interrompe a metà i motori mancano: basta rilanciare l'installer.
- Il primo aggiornamento a questa versione ripulisce già le installazioni esistenti.
