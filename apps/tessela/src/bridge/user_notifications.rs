//! A tessela app's notifications in macOS's own list (UserNotifications).
//! Only from inside an app bundle: the framework asks for the process's
//! bundle id, and a bare `tessela` has none. `packaging/macos` makes
//! Tessela.app, whose stub is the executable the bridge is started from.
//!
//! What macOS shows comes from Tessela.app, with its name and icon, and the
//! app that posted it as the subtitle. Clicks and actions do not come back
//! yet (docs/adr/0029, "Em aberto").

use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNNotificationSound,
    UNUserNotificationCenter,
};
use serde_json::json;
use tessela_dbus::notifications::Notification;
use tessela_service::Topic;

use crate::providers::system;

/// Whether the user lets this bundle show notifications, as last answered.
static ALLOWED: AtomicBool = AtomicBool::new(false);

/// The bundle the process runs from, if any.
pub fn bundle() -> Option<String> {
    NSBundle::mainBundle().bundleIdentifier().map(|s| s.to_string())
}

fn identifier(id: u32) -> objc2::rc::Retained<NSString> {
    NSString::from_str(&format!("tessela-{id}"))
}

/// Ask macOS once (it asks the user the first time only) and say in `status`
/// what it answered.
pub fn start(bundle: String, status: Topic<serde_json::Value>) {
    let done = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        let granted = granted.as_bool();
        ALLOWED.store(granted, Ordering::SeqCst);
        // SAFETY: the framework passes a valid NSError or null.
        let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        status.publish(match (granted, error) {
            (true, _) => system::status("ok", json!({ "shownBy": "UserNotifications", "bundle": bundle })),
            (false, why) => system::status(
                "denied",
                json!({ "shownBy": "UserNotifications", "bundle": bundle, "why": why.unwrap_or_else(|| "turned off in System Settings > Notifications".into()) }),
            ),
        });
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &done);
}

/// Show `n` as notification `id`; the same id replaces what was shown.
pub fn show(id: u32, n: &Notification) {
    if !ALLOWED.load(Ordering::SeqCst) {
        return;
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&n.summary));
    content.setBody(&NSString::from_str(&n.body));
    content.setSubtitle(&NSString::from_str(&n.app_name));
    content.setThreadIdentifier(&NSString::from_str(&n.from));
    if n.urgency >= 2 {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
    }
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&identifier(id), &content, None);
    let failed = RcBlock::new(|error: *mut NSError| {
        // SAFETY: as above.
        if let Some(e) = unsafe { error.as_ref() } {
            log::warn!("UserNotifications: {}", e.localizedDescription());
        }
    });
    UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, Some(&failed));
}

/// Take notification `id` out of macOS's list.
pub fn remove(id: u32) {
    if !ALLOWED.load(Ordering::SeqCst) {
        return;
    }
    let ids = NSArray::from_retained_slice(&[identifier(id)]);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.removeDeliveredNotificationsWithIdentifiers(&ids);
    center.removePendingNotificationRequestsWithIdentifiers(&ids);
}
