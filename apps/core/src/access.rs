//! Permessi lato host (§7) applicabili con Sunshine ufficiale: accesso, «bussa»,
//! fasce orarie, scadenza, posti. Il filtro degli input richiede il fork (ADR 0011).

use std::time::Duration;

use falco_proto::Permissions;
use falco_proto::ipc::events;
use falco_proto::permissions::PermissionOverrides;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::core::{Core, Shared, now};

/// Ospite collegato (sessione approvata).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveGuest {
    pub friend_id: String,
    pub name: String,
    pub since: i64,
    /// Ha risposto almeno una volta ai controlli di questa sessione.
    #[serde(skip)]
    pub reached: bool,
    /// Controlli di fila in cui non risultava più collegato.
    #[serde(skip)]
    pub misses: u8,
}

/// Richiesta «bussa» in attesa di una risposta dell'host.
pub struct Knock {
    pub name: String,
    pub answer: oneshot::Sender<bool>,
}

/// Chiude la richiesta quando chi bussa smette di aspettare, comunque vada (risposta, tempo
/// scaduto, connessione caduta): l'avviso sparisce dalla finestra.
struct KnockGuard {
    shared: Shared,
    friend_id: String,
}

impl Drop for KnockGuard {
    fn drop(&mut self) {
        let (shared, id) = (self.shared.clone(), std::mem::take(&mut self.friend_id));
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let mut c = shared.lock().await;
                // Ha bussato di nuovo nel frattempo: la richiesta aperta è quella nuova
                if c.knocks.get(&id).is_none_or(|k| k.answer.is_closed()) {
                    c.knocks.remove(&id);
                    c.emit(events::SESSION_KNOCK_ENDED, json!({ "friendId": id }));
                }
            });
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "result")]
pub enum KnockAnswer {
    Accepted { permissions: Box<Permissions> },
    Declined { reason: String },
}

/// Permessi cambiati per un amico collegato: glieli manda, così le sue icone (tastiera, mouse,
/// controller) si aggiornano subito. Senza risposta non cambia nulla: in Sunshine valgono già.
pub async fn push_permissions(shared: &Shared, friend_id: &str) {
    let (me, perms) = {
        let c = shared.lock().await;
        if !c.guests.contains_key(friend_id) {
            return;
        }
        (c.me.as_ref().map(|m| m.identity.clone()), effective(&c, friend_id))
    };
    let (Some(me), Some(perms)) = (me, perms) else { return };
    let Some(addr) = crate::social::reach(shared, friend_id).await else { return };
    let Ok(body) = serde_json::to_value(&perms) else { return };
    let sent = tokio::task::spawn_blocking(move || {
        crate::social::fpp_call(
            &me,
            "POST",
            &addr,
            "/v1/session/permissions",
            Some(&body),
            None,
            std::time::Duration::from_secs(5),
        )
    })
    .await;
    if !matches!(sent, Ok(Ok((204, _, _)))) {
        tracing::warn!("permessi nuovi non recapitati all'ospite {friend_id}");
    }
}

/// Permessi effettivi di un amico adesso (ruolo + override, scadenza).
pub fn effective(c: &Core, friend_id: &str) -> Option<Permissions> {
    let (role, overrides, _) = c.db.permissions(friend_id).ok().flatten()?;
    let role = serde_json::from_value(json!(role)).ok()?;
    let o: PermissionOverrides = serde_json::from_str(&overrides).unwrap_or_default();
    Some(Permissions::resolve(role, &o).effective(now()))
}

/// Giorno della settimana (0 = lunedì) e minuto locale.
fn local_time() -> (u8, u16) {
    let secs = now() + local_offset_s();
    let days = secs.div_euclid(86_400);
    let minute = (secs.rem_euclid(86_400) / 60) as u16;
    // 1970-01-01 era giovedì (3 se lunedì = 0)
    (((days + 3).rem_euclid(7)) as u8, minute)
}

/// Scostamento dall'UTC adesso. Letto ogni volta dal sistema (ora legale e viaggi compresi), senza
/// avviare PowerShell o `date`.
fn local_offset_s() -> i64 {
    std::env::var("FALCO_TZ_OFFSET_MIN")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .map(|m| m * 60)
        .or_else(|| {
            time::UtcOffset::current_local_offset().ok().map(|o| i64::from(o.whole_seconds()))
        })
        .unwrap_or(0)
}

/// Dispositivi che almeno un amico può usare: gli altri restano spenti in Sunshine.
/// Default: nessuno, cioè ogni ospite può solo guardare (ADR 0015).
pub fn wanted_inputs(c: &Core) -> falco_engines::sunshine::Inputs {
    // Filtro per ospite dentro Sunshine: dispositivi accesi, decide il permesso di ciascuno
    if c.host.per_client {
        return falco_engines::sunshine::Inputs { keyboard: true, mouse: true, controller: true };
    }
    let mut i = falco_engines::sunshine::Inputs::default();
    for f in c.db.friends().unwrap_or_default() {
        if let Some(p) = effective(c, &f.id) {
            i.keyboard |= p.keyboard;
            i.mouse |= p.mouse;
            i.controller |= p.gamepads > 0;
        }
    }
    i
}

/// Riavvia Sunshine se gli input da accendere sono cambiati; con ospiti collegati aspetta la fine.
pub async fn sync_inputs(shared: &Shared) {
    // Con il filtro per ospite i permessi valgono subito: niente riavvio, nessuno si disconnette
    if shared.lock().await.host.per_client {
        apply_all(shared).await;
        return;
    }
    let (restart, pending) = {
        let mut c = shared.lock().await;
        let wanted = wanted_inputs(&c);
        let running = c.host.api().is_some();
        let differs = running && wanted != c.host.inputs;
        // Ospiti collegati o un'associazione in corso: il riavvio aspetta
        let busy = !c.guests.is_empty() || crate::invites::pairing_active();
        c.inputs_pending = differs && busy;
        (differs && !busy, c.inputs_pending)
    };
    if pending {
        shared
            .lock()
            .await
            .emit(events::HOST_STATE, json!({ "state": "ready", "message": "inputs-pending" }));
    }
    if restart {
        let user = shared.lock().await.user_available;
        crate::core::set_available(shared.clone(), false).await;
        crate::core::set_available(shared.clone(), true).await;
        shared.lock().await.user_available = user;
    }
}

/// Il client Sunshine di un amico deve essere abilitato adesso?
fn should_enable(c: &Core, friend_id: &str, p: &Permissions) -> bool {
    let (day, minute) = local_time();
    p.view
        && p.allowed_at(day, minute)
        && (enters_freely(c, friend_id, p) || c.guests.contains_key(friend_id))
}

/// Entra senza chiedere? Chi è stato espulso deve farsi riaccettare.
fn enters_freely(c: &Core, friend_id: &str, p: &Permissions) -> bool {
    p.auto_join && !c.kicked.contains(friend_id)
}

/// Allinea Sunshine ai permessi: abilita o blocca ogni client associato.
/// Cosa applicare in Sunshine per un amico.
struct Plan {
    friend: String,
    name: String,
    uuid: Option<String>,
    enabled: bool,
    keyboard: bool,
    mouse: bool,
    controller: bool,
}

pub async fn apply_all(shared: &Shared) {
    revoke_pending(shared).await;
    let (api, plan) = {
        let c = shared.lock().await;
        let Some(api) = c.host.api() else { return };
        let friends = c.db.friends().unwrap_or_default();
        let per_client = c.host.per_client;
        let plan: Vec<Plan> = friends
            .iter()
            .filter_map(|f| {
                let uuid = c.db.permissions(&f.id).ok().flatten()?.2;
                let p = effective(&c, &f.id)?;
                let on = should_enable(&c, &f.id, &p);
                Some(Plan {
                    friend: f.id.clone(),
                    name: f.name.clone(),
                    uuid,
                    enabled: on,
                    keyboard: on && p.keyboard,
                    mouse: on && p.mouse,
                    controller: on && p.gamepads > 0,
                })
            })
            .collect();
        (api, (plan, per_client))
    };
    let (plan, per_client) = plan;
    let learned = tokio::task::spawn_blocking(move || {
        let current = api.clients().unwrap_or_default();
        let owners: Vec<Owner> =
            plan.iter().map(|p| Owner { name: p.name.clone(), uuid: p.uuid.clone() }).collect();
        let mut learned = Vec::new();
        for (p, uuids) in plan.iter().zip(clients_of(&owners, &current)) {
            // Uuid salvato assente o sparito (pairing rifatto): si impara il più recente
            if !uuids.is_empty() && p.uuid.as_ref().is_none_or(|u| !uuids.contains(u)) {
                learned.push((p.friend.clone(), uuids[uuids.len() - 1].clone()));
            }
            for uuid in &uuids {
                if current.iter().any(|c| c.uuid == *uuid && c.enabled != p.enabled) {
                    let _ = api.set_enabled(uuid, p.enabled);
                }
                if per_client
                    && let Err(e) = api.set_inputs(uuid, p.keyboard, p.mouse, p.controller)
                {
                    tracing::warn!("permessi di input per {} non applicati: {e}", p.name);
                }
            }
        }
        learned
    })
    .await
    .unwrap_or_default();
    if !learned.is_empty() {
        let c = shared.lock().await;
        for (fid, uuid) in learned {
            let _ = c.db.set_client_cert(&fid, &uuid);
        }
    }
}

/// Amico visto da Sunshine: nome con cui è stato associato e uuid salvato.
struct Owner {
    name: String,
    uuid: Option<String>,
}

/// Client di Sunshine di ciascun amico, dal più vecchio al più recente: l'uuid salvato più quelli
/// con il suo nome (un pairing rifatto aggiunge un client e non toglie il vecchio). I permessi
/// vanno applicati a tutti: il certificato in uso è uno di questi e non si sa quale. Il nome non
/// basta se due amici si chiamano uguale, e un uuid salvato da un amico non va mai a un altro.
/// Nessun client viene tolto qui: rimuovere un «duplicato» toglieva a volte quello in uso (401).
fn clients_of(
    owners: &[Owner],
    current: &[falco_engines::sunshine_api::PairedClient],
) -> Vec<Vec<String>> {
    owners
        .iter()
        .map(|o| {
            let unique_name = owners.iter().filter(|x| x.name == o.name).count() == 1;
            current
                .iter()
                .filter(|c| {
                    let saved = o.uuid.as_deref() == Some(c.uuid.as_str());
                    let someone_elses =
                        owners.iter().any(|x| x.uuid.as_deref() == Some(c.uuid.as_str()));
                    saved || (unique_name && c.name == o.name && !someone_elses)
                })
                .map(|c| c.uuid.clone())
                .collect()
        })
        .collect()
}

/// Attesa massima di una condivisione in avvio quando qualcuno bussa.
pub const HOST_STARTUP_WAIT_S: u64 = 30;

/// La condivisione è pronta? Se è in avvio (per esempio subito dopo «Invita», quando l'invito
/// arriva prima che Sunshine abbia provato gli encoder) si aspetta invece di rifiutare.
async fn hosting_ready(shared: &Shared) -> bool {
    for _ in 0..HOST_STARTUP_WAIT_S * 2 {
        {
            let mut c = shared.lock().await;
            // «Pronto» non basta: il processo deve essere ancora vivo (vedi host_watchdog)
            if c.host.api().is_some() && c.host.alive() {
                return true;
            }
            if c.host.state != crate::host::HostState::Starting {
                return false;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Posti finiti? Chi risulta già dentro (rientro dopo un cambio di qualità o un crash) ha il suo.
fn is_full(c: &Core, friend_id: &str) -> bool {
    !c.guests.contains_key(friend_id)
        && c.guests.len() >= usize::from(c.config.config().host.max_guests)
}

/// Un amico bussa (§7 «Bussare»): controlli dell'host e, se serve, approvazione.
pub async fn knock(shared: &Shared, friend_id: &str) -> KnockAnswer {
    let declined = |r: &str| KnockAnswer::Declined { reason: r.to_owned() };
    if !hosting_ready(shared).await {
        return declined("not-hosting");
    }
    let (mut perms, name, full, timeout_s, free) = {
        let c = shared.lock().await;
        let Some(p) = effective(&c, friend_id) else { return declined("unknown") };
        let name = c.db.friend(friend_id).ok().flatten().map(|f| f.name).unwrap_or_default();
        let cfg = c.config.config();
        let full = is_full(&c, friend_id);
        let free = enters_freely(&c, friend_id, &p);
        (p, name, full, cfg.host.knock_timeout_s, free)
    };
    if !perms.view {
        return declined("no-access");
    }
    let (day, minute) = local_time();
    if !perms.allowed_at(day, minute) {
        return declined("schedule");
    }
    if full {
        return declined("full");
    }
    if !free {
        let (tx, rx) = oneshot::channel();
        let guard = KnockGuard { shared: shared.clone(), friend_id: friend_id.to_owned() };
        {
            let mut c = shared.lock().await;
            c.knocks.insert(friend_id.to_owned(), Knock { name: name.clone(), answer: tx });
            c.emit(events::SESSION_KNOCK, json!({ "friendId": friend_id, "name": name }));
            c.notify_user(
                &format!("{name} vuole entrare"),
                "Apri Falco per accettare o rifiutare.",
            );
        }
        let answer = tokio::time::timeout(Duration::from_secs(u64::from(timeout_s)), rx).await;
        drop(guard);
        match answer {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return declined("declined"),
            _ => return declined("no-answer"),
        }
    }
    {
        let mut c = shared.lock().await;
        // Durante l'attesa possono essere entrati altri, o la condivisione essere finita
        if c.host.api().is_none() {
            return declined("not-hosting");
        }
        if is_full(&c, friend_id) {
            return declined("full");
        }
        // E l'amico può essere stato rimosso, o i suoi permessi cambiati
        perms = match effective(&c, friend_id) {
            Some(p) if p.view => p,
            Some(_) => return declined("no-access"),
            None => return declined("unknown"),
        };
        c.guests.insert(
            friend_id.to_owned(),
            ActiveGuest {
                friend_id: friend_id.to_owned(),
                name,
                since: now(),
                reached: false,
                misses: 0,
            },
        );
        c.kicked.remove(friend_id);
        emit_guests(&mut c);
    }
    apply_all(shared).await;
    KnockAnswer::Accepted { permissions: Box::new(perms) }
}

/// L'ospite ha lasciato la sessione: chi non entra da solo torna bloccato. Vale anche per chi
/// stava ancora bussando e ci ha ripensato.
pub async fn leave(shared: &Shared, friend_id: &str) {
    {
        let mut c = shared.lock().await;
        c.knocks.remove(friend_id);
        c.guests.remove(friend_id);
        emit_guests(&mut c);
    }
    apply_all(shared).await;
    // Permessi cambiati durante la sessione: si applicano ora che è finita
    if shared.lock().await.inputs_pending {
        sync_inputs(shared).await;
    }
}

/// «Espelli»: chiude in Sunshine la sessione di quell'ospite e solo la sua. Per rientrare deve
/// bussare e farsi accettare, anche se di solito entra da solo.
pub async fn kick(shared: &Shared, friend_id: &str) {
    let (api, name, owners) = {
        let mut c = shared.lock().await;
        c.guests.remove(friend_id);
        c.kicked.insert(friend_id.to_owned());
        emit_guests(&mut c);
        let name = c.db.friend(friend_id).ok().flatten().map(|f| f.name);
        (c.host.api(), name, owners(&c))
    };
    // Ogni suo client noto viene spento: Sunshine chiude la sessione di chi spegne
    apply_all(shared).await;
    // Client con il suo nome che non si sa di chi siano (due amici con lo stesso nome): via
    let (Some(api), Some(name)) = (api, name) else { return };
    let _ = tokio::task::spawn_blocking(move || {
        let current = api.clients().unwrap_or_default();
        if owners.iter().filter(|o| o.name == name).count() > 1 {
            for uuid in to_revoke(&Revoked { name, uuid: None }, &owners, &current) {
                revoke_client(&api, &uuid);
            }
        }
    })
    .await;
}

/// Amico rimosso o bloccato di cui revocare le associazioni in Sunshine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Revoked {
    name: String,
    uuid: Option<String>,
}

/// Revoche ancora da fare: Sunshine risponde solo mentre si condivide, quindi restano salvate.
const REVOKED_KEY: &str = "revoked-clients";

fn pending_revocations(c: &Core) -> Vec<Revoked> {
    let saved = c.db.meta(REVOKED_KEY).ok().flatten();
    saved.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

fn save_revocations(c: &Core, list: &[Revoked]) {
    let json = serde_json::to_string(list).unwrap_or_else(|_| "[]".into());
    if let Err(e) = c.db.set_meta(REVOKED_KEY, &json) {
        tracing::error!("revoca non salvata: {e}");
    }
}

/// Segna da revocare tutte le associazioni di un amico e lo toglie dagli ospiti. Da chiamare
/// prima di cancellarlo dal database, poi [`revoke_pending`].
pub fn mark_revoked(c: &mut Core, friend_id: &str) {
    if c.guests.remove(friend_id).is_some() {
        emit_guests(c);
    }
    c.kicked.remove(friend_id);
    let Some(f) = c.db.friend(friend_id).ok().flatten() else { return };
    let uuid = c.db.permissions(friend_id).ok().flatten().and_then(|p| p.2);
    let mut list = pending_revocations(c);
    list.push(Revoked { name: f.name, uuid });
    save_revocations(c, &list);
}

/// Toglie da Sunshine le associazioni in attesa di revoca. Se non risponde si riprova più tardi.
pub async fn revoke_pending(shared: &Shared) {
    let (api, list, owners) = {
        let c = shared.lock().await;
        // Anche durante l'avvio: le revoche vanno fatte prima di accettare qualcuno
        (c.host.api_any(), pending_revocations(&c), owners(&c))
    };
    let Some(api) = api else { return };
    if list.is_empty() {
        return;
    }
    let done = tokio::task::spawn_blocking(move || {
        let Ok(current) = api.clients() else { return Vec::new() };
        let mut done = Vec::new();
        for r in list {
            // Tutti, anche se uno fallisce
            let failed = to_revoke(&r, &owners, &current)
                .iter()
                .filter(|uuid| !revoke_client(&api, uuid))
                .count();
            if failed == 0 {
                done.push(r);
            }
        }
        done
    })
    .await
    .unwrap_or_default();
    let c = shared.lock().await;
    let left: Vec<Revoked> =
        pending_revocations(&c).into_iter().filter(|r| !done.contains(r)).collect();
    save_revocations(&c, &left);
}

/// Spegne e poi dissocia: togliere l'associazione da sola lascia viva una sessione in corso.
fn revoke_client(api: &falco_engines::sunshine_api::SunshineApi, uuid: &str) -> bool {
    let _ = api.set_enabled(uuid, false);
    let removed = api.unpair(uuid);
    if let Err(e) = &removed {
        tracing::warn!("associazione {uuid} non revocata: {e}");
    }
    removed.is_ok()
}

fn owners(c: &Core) -> Vec<Owner> {
    let uuid = |id: &str| c.db.permissions(id).ok().flatten().and_then(|p| p.2);
    c.db.friends()
        .unwrap_or_default()
        .into_iter()
        .map(|f| Owner { uuid: uuid(&f.id), name: f.name })
        .collect()
}

/// Client da togliere per un amico: il suo e tutti quelli con il suo nome, tranne quelli che
/// risultano di un altro amico. Nel dubbio (omonimi) si revoca: chi resta si riassocia.
fn to_revoke(
    r: &Revoked,
    owners: &[Owner],
    current: &[falco_engines::sunshine_api::PairedClient],
) -> Vec<String> {
    current
        .iter()
        .filter(|c| {
            let is = |u: &Option<String>| u.as_deref() == Some(c.uuid.as_str());
            !owners.iter().any(|o| is(&o.uuid)) && (is(&r.uuid) || c.name == r.name)
        })
        .map(|c| c.uuid.clone())
        .collect()
}

/// Controlli di fila andati male prima di liberare il posto di un ospite.
const GUEST_MISSES: u8 = 3;
/// Un ospite appena entrato sta ancora avviando Moonlight.
const GUEST_GRACE_S: i64 = 90;

/// Esito del controllo su un ospite: `None` = non risponde.
type GuestCheck = Option<falco_proto::fpp::Presence>;

/// Aggiorna i controlli mancati di un ospite; vero se il suo posto va liberato.
///
/// Chi risponde dice se è ancora nella nostra sessione (le versioni vecchie non lo dicono: si
/// tiene). Il silenzio conta solo se prima rispondeva: alcune reti lasciano passare l'ospite
/// verso l'host ma non il contrario.
fn guest_gone(g: &mut ActiveGuest, check: &GuestCheck) -> bool {
    let missing = match check {
        Some(p) => {
            g.reached = true;
            p.in_your_session == Some(false)
        }
        None => g.reached,
    };
    g.misses = if missing { g.misses.saturating_add(1) } else { 0 };
    g.misses >= GUEST_MISSES
}

/// PC spento, Falco chiuso di colpo, rete caduta: nessuno manda «esco» e il posto resterebbe
/// occupato fino alla fine della condivisione.
async fn drop_lost_guests(shared: &Shared) {
    let ids: Vec<(String, i64)> = {
        let c = shared.lock().await;
        c.guests
            .values()
            .filter(|g| now() - g.since >= GUEST_GRACE_S)
            .map(|g| (g.friend_id.clone(), g.since))
            .collect()
    };
    for (id, since) in ids {
        let check = crate::social::ask_presence(shared, &id).await;
        let gone = {
            let mut c = shared.lock().await;
            // Rientrato nel frattempo: è un'altra sessione
            c.guests
                .get_mut(&id)
                .filter(|g| g.since == since)
                .is_some_and(|g| guest_gone(g, &check))
        };
        if gone {
            tracing::warn!("ospite {id} sparito senza uscire: posto liberato");
            leave(shared, &id).await;
        }
    }
}

pub fn emit_guests(c: &mut Core) {
    let list: Vec<&ActiveGuest> = c.guests.values().collect();
    c.emit(events::HOST_GUESTS, json!({ "guests": list }));
    sync_input_monitor(c);
}

/// Il monitor degli input gira solo con la finestra aperta (è lei che accende le icone) e con
/// ospiti che possono usare almeno un dispositivo.
pub fn sync_input_monitor(c: &mut Core) {
    let i = c.host.inputs;
    let wanted =
        c.ui_clients > 0 && !c.guests.is_empty() && (i.keyboard || i.mouse || i.controller);
    if wanted && c.input_monitor.is_none() {
        c.input_monitor = Some(crate::input_monitor::InputMonitor::start(c.event_sender()));
    } else if !wanted {
        c.input_monitor = None;
    }
}

/// Ricontrolla fasce orarie e scadenze ogni minuto mentre si ospita.
pub async fn run(shared: Shared) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop_lost_guests(&shared).await;
        apply_all(&shared).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{ActiveGuest, GUEST_MISSES, Owner, Revoked, clients_of, guest_gone, to_revoke};
    use falco_engines::sunshine_api::PairedClient;

    fn sc(uuid: &str, name: &str) -> PairedClient {
        PairedClient { uuid: uuid.into(), name: name.into(), enabled: true }
    }

    fn owner(name: &str, uuid: Option<&str>) -> Owner {
        Owner { name: name.into(), uuid: uuid.map(Into::into) }
    }

    #[test]
    fn permissions_reach_every_client_of_a_repaired_friend() {
        // Pairing rifatto: uuid salvato vecchio, client nuovo con lo stesso nome
        let current = [sc("OLD", "Marco"), sc("NEW", "Marco"), sc("G1", "Gio")];
        let got = clients_of(&[owner("Marco", Some("OLD")), owner("Gio", None)], &current);
        assert_eq!(got, vec![vec!["OLD".to_string(), "NEW".into()], vec!["G1".into()]]);
        // Uuid salvato sparito: restano quelli con il nome
        let got = clients_of(&[owner("Marco", Some("GONE"))], &current);
        assert_eq!(got, vec![vec!["OLD".to_string(), "NEW".into()]]);
    }

    #[test]
    fn same_name_friends_never_share_clients() {
        let current = [sc("A", "Luca"), sc("B", "Luca"), sc("C", "Luca")];
        let got = clients_of(&[owner("Luca", Some("A")), owner("Luca", Some("B"))], &current);
        // Il nome è ambiguo: solo l'uuid salvato, «C» non va a nessuno dei due
        assert_eq!(got, vec![vec!["A".to_string()], vec!["B".into()]]);
        // Uuid salvato da un altro amico (rinominato come lui): mai preso per nome
        let got = clients_of(&[owner("Luca", None), owner("Gio", Some("A"))], &current);
        assert_eq!(got, vec![vec!["B".to_string(), "C".into()], vec!["A".into()]]);
    }

    #[test]
    fn removing_a_friend_revokes_every_client_but_nobody_elses() {
        let current = [sc("OLD", "Marco"), sc("NEW", "Marco"), sc("G1", "Gio"), sc("X", "PC sala")];
        let marco = Revoked { name: "Marco".into(), uuid: Some("OLD".into()) };
        assert_eq!(to_revoke(&marco, &[owner("Gio", Some("G1"))], &current), ["OLD", "NEW"]);
        // Un altro Marco resta amico: il suo client salvato non si tocca
        let left = [owner("Marco", Some("NEW"))];
        assert_eq!(to_revoke(&marco, &left, &current), ["OLD"]);
    }

    #[test]
    fn lost_guests_free_their_place() {
        let guest = || ActiveGuest {
            friend_id: "a".into(),
            name: "A".into(),
            since: 0,
            reached: false,
            misses: 0,
        };
        let says = |x: Option<bool>| {
            Some(falco_proto::fpp::Presence {
                status: None,
                can_join: false,
                hosting: None,
                profile_updated_at: 0,
                sunshine_port: 47989,
                in_your_session: x,
            })
        };
        // Mai raggiunto (rete a senso unico) o versione vecchia: resta
        let mut g = guest();
        assert!((0..10).all(|_| !guest_gone(&mut g, &None)));
        assert!((0..10).all(|_| !guest_gone(&mut g, &says(None))));
        // Rispondeva e poi tace: via dopo GUEST_MISSES controlli, non al primo
        assert!((1..GUEST_MISSES).all(|_| !guest_gone(&mut g, &None)));
        assert!(guest_gone(&mut g, &None));
        // Falco riavviato: risponde ma non è più qui. Una risposta buona azzera il conto
        let mut g = guest();
        assert!(!guest_gone(&mut g, &says(Some(false))));
        assert!(!guest_gone(&mut g, &says(Some(true))));
        assert!((1..GUEST_MISSES).all(|_| !guest_gone(&mut g, &says(Some(false)))));
        assert!(guest_gone(&mut g, &says(Some(false))));
    }

    #[test]
    fn offset_comes_from_the_system() {
        // Da −12 a +14 ore: basta che il sistema risponda con un valore sensato
        assert!((-43_200..=50_400).contains(&super::local_offset_s()));
        assert!(time::UtcOffset::current_local_offset().is_ok());
    }

    #[test]
    fn weekday_math() {
        // Lunedì 2026-11-16 12:00 UTC
        let ts: i64 = 1_794_830_400;
        let days = ts.div_euclid(86_400);
        assert_eq!((days + 3).rem_euclid(7), 0);
    }
}
