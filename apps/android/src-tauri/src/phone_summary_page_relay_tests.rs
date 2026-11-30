//! T10.9b review: the Summaries section's computers through the real relay in process. The
//! production `Computers` for `PhoneSync` is wrapped only to count its relay requests (each
//! `devices` call is one request). Every name holds `sync`.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::phone_summary_page::{
    Computers, PhoneSummariesView, ServiceChoice, StepChoice, page, page_listing, pick, reread,
    set_order,
};

use super::*;

/// `PhoneSync`'s own answers, with its relay requests counted.
struct Counted<'a> {
    sync: &'a PhoneSync,
    requests: AtomicUsize,
}

impl<'a> Counted<'a> {
    fn new(sync: &'a PhoneSync) -> Self {
        Self {
            sync,
            requests: AtomicUsize::new(0),
        }
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

impl Computers for Counted<'_> {
    fn on(&self, services: &Services) -> bool {
        Computers::on(self.sync, services)
    }
    fn devices(
        &self,
        services: &Services,
    ) -> Result<Vec<earshot_views::sync::SyncDeviceView>, PhoneError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        Computers::devices(self.sync, services)
    }
    fn names(&self) -> std::collections::BTreeMap<DeviceId, earshot_views::summary_order::Named> {
        Computers::names(self.sync)
    }
}

fn keys() -> Arc<dyn earshot_keystore_android::ApiKeyVault> {
    online::no_keys()
}

fn offered(view: &PhoneSummariesView) -> Vec<StepChoice> {
    view.offered.iter().map(|v| v.step.clone()).collect()
}

fn computer_step(svc: &Services) -> StepChoice {
    StepChoice::Computer {
        device: id_of(svc).to_string(),
    }
}

/// Listed only on the section's opening, only while sync is set up and on: the computer that
/// offers summaries, never a device that does not (a second phone) or this phone.
#[test]
fn sync_phone_summaries_list_only_offering_computers_when_set_up_and_on() {
    let (env, computer, phone) = joined(quick());
    let _helper = helper_of(&computer);
    // A second phone in the vault, which offers no summaries.
    let other = phone_with(quick());
    join(&other.svc, &other.sync, &env.relay.url(), computer.code()).unwrap();
    let keys = keys();
    let counted = Counted::new(&phone.sync);

    let view = page(&phone.svc, Some(&counted), &*keys).unwrap();
    assert_eq!(counted.requests(), 1);
    assert_eq!(offered(&view), [computer_step(&computer.svc)]);
    assert!(!offered(&view).contains(&computer_step(&other.svc)));
    assert!(!offered(&view).contains(&computer_step(&phone.svc)));
    assert_eq!(view.devices_problem, None);
    assert!(
        view.offered[0].label.starts_with("On Invented desk"),
        "named from what the relay listed: {}",
        view.offered[0].label
    );

    // Not listing: no request.
    let quiet = page_listing(&phone.svc, Some(&counted), &*keys, false).unwrap();
    assert_eq!(counted.requests(), 1);
    assert!(quiet.offered.is_empty());

    // Sync off: no request either.
    earshot_runtime::sync::set_sync_on(&phone.svc, false).unwrap();
    let off = page(&phone.svc, Some(&counted), &*keys).unwrap();
    assert_eq!(counted.requests(), 1);
    assert!(off.offered.is_empty());
    assert_eq!(off.devices_problem, None);
}

/// A phone not set up asks nothing.
#[test]
fn sync_phone_summaries_not_set_up_asks_nothing() {
    let phone = phone_with(quick());
    let keys = keys();
    let counted = Counted::new(&phone.sync);
    let view = page(&phone.svc, Some(&counted), &*keys).unwrap();
    assert_eq!(counted.requests(), 0);
    assert!(view.offered.is_empty());
    assert_eq!(view.devices_problem, None);
}

/// A relay that cannot be reached: the opening says why (fixed copy); every change answers at
/// once without asking it, with the order as stored.
#[test]
fn sync_phone_summaries_an_unreachable_relay_is_said_and_never_asked_by_a_change() {
    let (env, computer, phone) = joined(quick());
    let desk = computer_step(&computer.svc);
    let keys = keys();
    let counted = Counted::new(&phone.sync);
    drop(env);
    let view = page(&phone.svc, Some(&counted), &*keys).unwrap();
    assert_eq!(counted.requests(), 1);
    let problem = view.devices_problem.expect("the problem is said");
    assert!(!problem.contains("127.0.0.1"), "fixed copy: {problem}");

    let read = |s: &Services| reread(s, Some(&counted), &*keys);
    let started = std::time::Instant::now();
    let ticked = set_order(&phone.svc, std::slice::from_ref(&desk), None, &read)
        .unwrap()
        .expect("read again");
    pick(&phone.svc, ServiceChoice::OwnServer, &read)
        .unwrap()
        .expect("read again");
    assert_eq!(counted.requests(), 1, "no change asks the relay");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        ticked
            .steps
            .iter()
            .map(|s| s.step.clone())
            .collect::<Vec<_>>(),
        [desk]
    );
}
