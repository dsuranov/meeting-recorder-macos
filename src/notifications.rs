use crate::controller::Action;
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, ProtocolObject},
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSSet, NSString, NSUUID};
use objc2_user_notifications::*;
use serde::Serialize;
use std::{ptr::NonNull, sync::mpsc::Sender};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    #[default]
    Unknown,
    Allowed,
    Quiet,
    Denied,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Offer {
    Start(&'static str),
    End,
}

#[derive(Debug)]
pub struct Reminder {
    pub id: String,
    pub offer: Offer,
    pub accepted_by_system: bool,
}
impl Reminder {
    pub fn matches(&self, id: &str, active: &crate::engine::Result<Option<&'static str>>) -> bool {
        self.id == id
            && match (self.offer, active) {
                (Offer::Start(expected), Ok(Some(actual))) => expected == *actual,
                (Offer::End, Ok(None)) => true,
                _ => false,
            }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Sender<Action>]
    pub struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(&self, _: &UNUserNotificationCenter, _: &UNNotification, done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
            done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_respond(&self, _: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
            let action = response.actionIdentifier();
            let confirm = if *action == *unsafe { UNNotificationDefaultActionIdentifier } || action.to_string() == "confirm" {
                Some(true)
            } else if action.to_string() == "skip" { Some(false) } else { None };
            if let Some(confirm) = confirm {
                let id = response.notification().request().identifier().to_string();
                let _ = self.ivars().send(Action::Respond { id, confirm });
            }
            done.call(());
        }
    }
);

const START: &str = "meeting-start";
const END: &str = "meeting-end";

fn category(id: &str, primary: &str, secondary: &str) -> Retained<UNNotificationCategory> {
    let actions = [("confirm", primary), ("skip", secondary)].map(|(key, title)| {
        UNNotificationAction::actionWithIdentifier_title_options(
            &NSString::from_str(key),
            &NSString::from_str(title),
            UNNotificationActionOptions::empty(),
        )
    });
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(id),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    )
}

pub fn install(sender: Sender<Action>) -> Retained<Delegate> {
    let this = Delegate::alloc().set_ivars(sender);
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    center.setNotificationCategories(&NSSet::from_retained_slice(&[
        category(START, "Записать", "Пропустить"),
        category(END, "Сохранить", "Продолжить запись"),
    ]));
    // A previous launch cannot own a live call or recording in this process.
    center.removeAllPendingNotificationRequests();
    center.removeAllDeliveredNotifications();
    delegate
}

pub fn check_permission(sender: Sender<Action>) {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.getNotificationSettingsWithCompletionHandler(&RcBlock::new(
        move |settings: NonNull<UNNotificationSettings>| {
            let settings = unsafe { settings.as_ref() };
            let permission = match settings.authorizationStatus() {
                UNAuthorizationStatus::Authorized
                    if settings.alertSetting() == UNNotificationSetting::Enabled
                        && settings.alertStyle() != UNAlertStyle::None =>
                {
                    Permission::Allowed
                }
                UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional => {
                    Permission::Quiet
                }
                UNAuthorizationStatus::Denied => Permission::Denied,
                _ => Permission::Unknown,
            };
            let _ = sender.send(Action::Permission(permission));
        },
    ));
}

pub fn request_permission(sender: Sender<Action>) {
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &RcBlock::new(move |_: Bool, _: *mut NSError| check_permission(sender.clone())),
        );
}

pub fn post(offer: Offer, auto_finish: bool, sender: Sender<Action>) -> Reminder {
    let id = NSUUID::new().UUIDString();
    let content = UNMutableNotificationContent::new();
    let (category, title, body) = match offer {
        Offer::Start(app) => (START, "Записать встречу?", format!("{app} использует микрофон. Нажмите, чтобы начать запись.")),
        Offer::End => (END, "Встреча закончилась?", if auto_finish {
            "Запись сохранится через минуту. Выберите «Продолжить запись», если звонок ещё идёт."
        } else { "Приложение звонка освободило микрофон. Нажмите, чтобы сохранить запись." }.to_owned()),
    };
    content.setCategoryIdentifier(&NSString::from_str(category));
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(&body));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let key = id.to_string();
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(
            &request,
            Some(&RcBlock::new(move |error: *mut NSError| {
                let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
                let _ = sender.send(Action::Posted {
                    id: key.clone(),
                    error,
                });
            })),
        );
    Reminder {
        id: id.to_string(),
        offer,
        accepted_by_system: false,
    }
}

pub fn withdraw(id: &str) {
    let ids = NSArray::from_retained_slice(&[NSString::from_str(id)]);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.removePendingNotificationRequestsWithIdentifiers(&ids);
    center.removeDeliveredNotificationsWithIdentifiers(&ids);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_or_mismatched_system_notifications_cannot_control_a_recording() {
        let mut r = Reminder {
            id: "current".into(),
            offer: Offer::Start("Zoom"),
            accepted_by_system: true,
        };
        assert!(r.matches("current", &Ok(Some("Zoom"))));
        assert!(!r.matches("previous", &Ok(Some("Zoom"))));
        assert!(!r.matches("current", &Ok(Some("Chrome"))));
        assert!(!r.matches("current", &Ok(None)));
        r.offer = Offer::End;
        assert!(r.matches("current", &Ok(None)));
        assert!(!r.matches("current", &Ok(Some("Zoom"))));
        assert!(!r.matches("current", &Err("Не удалось проверить вход".into())));
    }
}
