// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `news:s` and `news:u`: notifications.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct News {
    _private: (),
}
impl Module for News {
    const NAME: &'static str = "NEWS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "news:s", kind: PortKind::Service, max_sessions: 2, commands: NEWS_S },
        Port { name: "news:u", kind: PortKind::Service, max_sessions: 1, commands: NEWS_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-system-stubs")
    }
}
impl State for News {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-system-stubs")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-system-stubs")
    }
}

static NEWS_S: &[Command<News>] = &[
    Command { id: 0x0001, name: "AddNotification", run: Some(News::add_notification_system) },
    Command { id: 0x0004, name: "ResetNotifications", run: Some(News::reset_notifications) },
    Command { id: 0x0005, name: "GetTotalNotifications", run: Some(News::get_total_notifications) },
    Command { id: 0x0006, name: "SetNewsDBHeader", run: Some(News::set_news_db_header) },
    Command { id: 0x0007, name: "SetNotificationHeader", run: Some(News::set_notification_header) },
    Command { id: 0x0008, name: "SetNotificationMessage", run: Some(News::set_notification_message) },
    Command { id: 0x0009, name: "SetNotificationImage", run: Some(News::set_notification_image) },
    Command { id: 0x000A, name: "GetNewsDBHeader", run: Some(News::get_news_db_header) },
    Command { id: 0x000B, name: "GetNotificationHeader", run: Some(News::get_notification_header) },
    Command { id: 0x000C, name: "GetNotificationMessage", run: Some(News::get_notification_message) },
    Command { id: 0x000D, name: "GetNotificationImage", run: Some(News::get_notification_image) },
    Command { id: 0x000E, name: "SetInfoLEDPattern", run: None },
    Command { id: 0x000F, name: "SyncArrivedNotifications", run: None },
    Command { id: 0x0010, name: "SyncOneArrivedNotification", run: None },
    Command { id: 0x0011, name: "SetAutomaticSyncFlag", run: Some(News::set_automatic_sync_flag) },
    Command { id: 0x0012, name: "SetNotificationHeaderOther", run: Some(News::set_notification_header_other) },
    Command { id: 0x0013, name: "WriteNewsDBSavedata", run: Some(News::write_news_db_savedata) },
    Command { id: 0x0014, name: "GetTotalArrivedNotifications", run: Some(News::get_total_arrived_notifications) },
];

static NEWS_U: &[Command<News>] = &[
    Command { id: 0x0001, name: "AddNotification", run: Some(News::add_notification) },
];

// Handlers of the tables above.
impl News {
    fn add_notification_system(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn reset_notifications(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_total_notifications(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_news_db_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_notification_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_notification_message(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_notification_image(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_news_db_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_notification_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_notification_message(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_notification_image(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_automatic_sync_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_notification_header_other(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn write_news_db_savedata(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_total_arrived_notifications(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn add_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
}
