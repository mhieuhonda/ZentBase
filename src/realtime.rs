//! G7 — cộng tác thời gian thực: kênh SSE theo dạng xem, presence và khóa mềm.
//!
//! Hub trong bộ nhớ tiến trình giữ danh sách kết nối theo từng view. Mọi thay
//! đổi bản ghi / cấu trúc bảng được đẩy qua `publish_record` / `publish_structure`;
//! trình duyệt nhận SSE rồi tự đổi dòng grid hoặc tải lại trang. Không có trạng
//! thái trong DB: một peer sống đúng theo kết nối SSE của nó, đóng tab là rời.
//!
//! G14 dùng lại đúng hub này cho chat — không kênh riêng song song: mỗi phòng
//! chat là một room (`join_chat`), presence chung cho cả hai loại, tín hiệu
//! "đang gõ" là trạng thái `typing` của peer (tương tự khóa mềm), và tin nhắn
//! mới / sửa / xoá đẩy qua `publish_chat`.
//!
//! G15 cũng vậy cho soạn thảo (`join_doc`): presence kèm con trỏ neo theo id
//! phần tử CRDT và màu ổn định theo người dùng; thao tác văn bản, lần lưu,
//! ảnh chụp nhật ký và tín hiệu reset nội dung đẩy qua `publish_doc`.
//!
//! Khóa mềm bản ghi chỉ là tín hiệu hiển thị ("X đang sửa") — không chặn ai ghi;
//! xung đột dữ liệu thật xử lý bằng last-write-wins ở tầng `data`, kèm cảnh báo
//! khi đóng/mở panel (so `modified_at` lúc mở với lúc lưu).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

/// Kênh đẩy xuống một trình duyệt đang mở view; đóng khi SSE đứt.
pub type PeerTx = mpsc::Sender<HubEvent>;

/// Dung tích kênh của một peer: đủ lớn cho một loạt sự kiện (import) mà không
/// làm request chờ; peer nào chậm hơn thế thì bị bỏ lại chờ lần quét tới.
const PEER_CHANNEL: usize = 128;

/// Một sự kiện đẩy xuống kết nối SSE.
#[derive(Clone)]
pub struct HubEvent {
    /// Tên sự kiện SSE: hello / presence / record / structure / message / ping.
    pub name: &'static str,
    /// Payload dạng JSON.
    pub data: String,
}

/// Người dùng đang mở view: một tab = một peer.
struct Peer {
    user_id: Uuid,
    username: String,
    display_name: String,
    /// Bản ghi panel / ô đang sửa (khóa mềm); None = chỉ đang xem.
    editing: Option<Uuid>,
    /// G14 — peer đang gõ tin nhắn trong phòng chat; view bảng luôn false.
    typing: bool,
    /// G15 — con trỏ soạn thảo (id phần tử neo, id phần tử đầu chọn);
    /// None = chưa gửi hoặc không trong room doc.
    cursor: Option<(String, String)>,
    tx: PeerTx,
}

/// Bảng màu presence: băm user_id cho ra màu ổn định — mọi client thấy
/// cùng một người dùng cùng một màu, không cần thương lượng gì thêm.
const PEER_COLORS: [&str; 10] = [
    "#e11d48", "#d97706", "#ca8a04", "#16a34a", "#0d9488", "#0891b2", "#2563eb", "#7c3aed",
    "#db2777", "#65a30d",
];

/// Màu hiển thị ổn định của một người dùng.
pub fn peer_color(user_id: Uuid) -> &'static str {
    let n = user_id.as_u128() % PEER_COLORS.len() as u128;
    PEER_COLORS[n as usize]
}

/// Phạm vi của một room: view dữ liệu của bảng (G7), phòng chat (G14) hay
/// trình soạn thảo tài liệu (G15). Quyết định fan-out: publish theo table_id
/// chỉ đụng room view, publish chat / doc chỉ đụng room chat / doc tương ứng.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Room theo view của bảng — table_id để fan-out theo bảng.
    View(Uuid),
    /// Room chat (G14) — key chính là room_id.
    Chat,
    /// Room soạn thảo (G15) — key chính là file_id.
    Doc,
}

/// Mọi peer của một view, kèm bảng để đẩy sự kiện theo table.
struct Room {
    scope: Scope,
    peers: HashMap<u64, Peer>,
}

/// Trung tâm realtime: room theo view, peer theo kết nối.
#[derive(Default)]
pub struct Hub {
    rooms: Mutex<HashMap<Uuid, Room>>,
    next_conn: AtomicU64,
}

/// Snapshot một peer gửi xuống client.
fn peer_json(p: &Peer) -> Value {
    json!({
        "user_id": p.user_id,
        "name": if p.display_name.is_empty() { &p.username } else { &p.display_name },
        "username": p.username,
        "color": peer_color(p.user_id),
        "editing": p.editing,
        "typing": p.typing,
        "cursor": p.cursor.as_ref().map(|(a, h)| json!({"a": a, "h": h})),
    })
}

/// Danh sách người đang trong phòng — payload sự kiện presence.
fn presence_value(room: &Room) -> Value {
    Value::Array(room.peers.values().map(peer_json).collect())
}

/// Sự kiện presence của cả room, đóng gói sẵn để gửi.
fn presence_event(room: &Room) -> HubEvent {
    HubEvent {
        name: "presence",
        data: presence_value(room).to_string(),
    }
}

impl Hub {
    /// Một trình duyệt mở view: đăng ký peer, gửi hello cho nó và báo presence
    /// cho những người còn lại. Trả receiver để nối vào luồng SSE; None khi
    /// phòng đã chật (cap chống một user mở hàng trăm tab làm kiệt kênh).
    pub fn join(
        &self,
        view_id: Uuid,
        table_id: Uuid,
        user_id: Uuid,
        username: &str,
        display_name: &str,
    ) -> Option<(u64, mpsc::Receiver<HubEvent>)> {
        self.join_room(
            view_id,
            Scope::View(table_id),
            user_id,
            username,
            display_name,
        )
    }

    /// G14 — một trình duyệt mở phòng chat: đăng ký peer và nhận presence
    /// như view dữ liệu (ai đang trong phòng, ai đang gõ).
    pub fn join_chat(
        &self,
        room_id: Uuid,
        user_id: Uuid,
        username: &str,
        display_name: &str,
    ) -> Option<(u64, mpsc::Receiver<HubEvent>)> {
        self.join_room(room_id, Scope::Chat, user_id, username, display_name)
    }

    /// G15 — một trình duyệt mở trình soạn thảo: peer của room theo tệp,
    /// presence chung của hub G7, kèm con trỏ và màu từng người.
    pub fn join_doc(
        &self,
        file_id: Uuid,
        user_id: Uuid,
        username: &str,
        display_name: &str,
    ) -> Option<(u64, mpsc::Receiver<HubEvent>)> {
        self.join_room(file_id, Scope::Doc, user_id, username, display_name)
    }

    /// G15 — cập nhật vị trí con trỏ của peer rồi báo presence. Neo con trỏ
    /// bằng id phần tử CRDT nên mọi replica dịch về đúng vị trí chữ của
    /// mình; chỉ peer của chính người gửi được đổi, như khóa mềm.
    pub fn set_cursor(
        &self,
        file_id: Uuid,
        conn: u64,
        user_id: Uuid,
        anchor: Option<String>,
        head: Option<String>,
    ) -> Option<HubEvent> {
        let mut rooms = self.lock();
        let room = rooms.get_mut(&file_id)?;
        let peer = room.peers.get_mut(&conn)?;
        if peer.user_id != user_id {
            return None;
        }
        let cursor = match (anchor, head) {
            (Some(a), Some(h)) => Some((a, h)),
            _ => None,
        };
        if peer.cursor == cursor {
            return None;
        }
        peer.cursor = cursor;
        let event = presence_event(room);
        for p in room.peers.values() {
            let _ = p.tx.try_send(event.clone());
        }
        Some(event)
    }

    /// Chung cho view (G7) và phòng chat (G14): key là view_id / room_id.
    /// None khi phòng đạt trần peer — client SSE thấy lỗi và thử lại sau.
    fn join_room(
        &self,
        key: Uuid,
        scope: Scope,
        user_id: Uuid,
        username: &str,
        display_name: &str,
    ) -> Option<(u64, mpsc::Receiver<HubEvent>)> {
        const MAX_PEERS_PER_ROOM: usize = 64;
        let (tx, rx) = mpsc::channel(PEER_CHANNEL);
        let conn = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let peer = Peer {
            user_id,
            username: username.to_owned(),
            display_name: display_name.to_owned(),
            editing: None,
            typing: false,
            cursor: None,
            tx: tx.clone(),
        };
        let hello = {
            let mut rooms = self.lock();
            let room = rooms.entry(key).or_insert_with(|| Room {
                scope,
                peers: HashMap::new(),
            });
            room.scope = scope;
            if room.peers.len() >= MAX_PEERS_PER_ROOM {
                return None;
            }
            room.peers.insert(conn, peer);
            // Hello cho người mới: id kết nối, chính mình, và presence hiện tại.
            let hello = HubEvent {
                name: "hello",
                data: json!({
                    "conn_id": conn,
                    "me": { "user_id": user_id, "username": username, "color": peer_color(user_id) },
                    "peers": presence_value(room),
                })
                .to_string(),
            };
            let event = presence_event(room);
            for p in room.peers.values() {
                let _ = p.tx.try_send(event.clone());
            }
            hello
        };
        // Hello đứng trước sự kiện presence vừa broadcast (dung tích kênh đủ).
        let _ = tx.try_send(hello);
        Some((conn, rx))
    }

    /// Đánh dấu peer bắt đầu / ngừng sửa một bản ghi (khóa mềm) rồi báo presence.
    /// Chỉ peer của chính người gửi mới được đổi — không mạo danh được nhau.
    pub fn set_editing(
        &self,
        view_id: Uuid,
        conn: u64,
        user_id: Uuid,
        record: Option<Uuid>,
    ) -> Option<HubEvent> {
        let mut rooms = self.lock();
        let room = rooms.get_mut(&view_id)?;
        let peer = room.peers.get_mut(&conn)?;
        if peer.user_id != user_id {
            return None;
        }
        peer.editing = record;
        let event = presence_event(room);
        for p in room.peers.values() {
            let _ = p.tx.try_send(event.clone());
        }
        Some(event)
    }

    /// G14 — đánh dấu peer đang gõ / ngừng gõ trong phòng chat rồi báo
    /// presence. Cùng quy tắc với khóa mềm: chỉ peer của người gửi được đổi.
    pub fn set_typing(
        &self,
        room_id: Uuid,
        conn: u64,
        user_id: Uuid,
        typing: bool,
    ) -> Option<HubEvent> {
        let mut rooms = self.lock();
        let room = rooms.get_mut(&room_id)?;
        let peer = room.peers.get_mut(&conn)?;
        if peer.user_id != user_id || peer.typing == typing {
            return None;
        }
        peer.typing = typing;
        let event = presence_event(room);
        for p in room.peers.values() {
            let _ = p.tx.try_send(event.clone());
        }
        Some(event)
    }

    /// Đẩy một thay đổi bản ghi tới mọi view của bảng: client tự đổi dòng
    /// tương ứng (`kind` = created / updated / trashed / restored / purged)
    /// hoặc tải lại cả view (kind = reload — dành cho thay đổi hàng loạt).
    pub fn publish_record(
        &self,
        table_id: Uuid,
        kind: &str,
        record_id: Option<Uuid>,
        actor_id: Uuid,
        actor: &str,
    ) {
        self.publish(table_id, "record", |view_id| {
            json!({
                "view_id": view_id,
                "kind": kind,
                "record_id": record_id,
                "actor_id": actor_id,
                "actor": actor,
            })
        });
    }

    /// Đẩy thay đổi cấu trúc (thêm / xoá / đổi tên cột, đổi tên bảng) — client
    /// tải lại view để render lại đúng cột.
    pub fn publish_structure(&self, table_id: Uuid, kind: &str, actor_id: Uuid, actor: &str) {
        self.publish(table_id, "structure", |view_id| {
            json!({
                "view_id": view_id,
                "kind": kind,
                "actor_id": actor_id,
                "actor": actor,
            })
        });
    }

    /// G14 — đẩy một tin nhắn chat tới mọi peer đang mở phòng (kind =
    /// created / edited / deleted). Payload chuẩn `event` + room + message +
    /// actor + at — mọi client nghe cùng một hình thái sự kiện; widget
    /// dashboard (G16) sau này nghe số liệu theo hình thái này.
    pub fn publish_chat(
        &self,
        room_id: Uuid,
        kind: &str,
        message_id: Uuid,
        actor_id: Uuid,
        actor: &str,
    ) {
        let event = HubEvent {
            name: "message",
            data: json!({
                "event": "chat.message",
                "room_id": room_id,
                "kind": kind,
                "message_id": message_id,
                "actor_id": actor_id,
                "actor": actor,
                "at": chrono::Utc::now().to_rfc3339(),
            })
            .to_string(),
        };
        let mut dead: Vec<u64> = vec![];
        {
            let rooms = self.lock();
            let Some(room) = rooms.get(&room_id) else {
                return;
            };
            if room.scope != Scope::Chat {
                return;
            }
            for (conn, peer) in room.peers.iter() {
                // V2-47: Full = client tụt hậu (burst import) — kênh còn
                // sống, KHÔNG đuổi; chỉ Closed (tab tắt) mới dọn.
                if matches!(
                    peer.tx.try_send(event.clone()),
                    Err(mpsc::error::TrySendError::Closed(_))
                ) {
                    dead.push(*conn);
                }
            }
        }
        if !dead.is_empty() {
            self.drop_peers(room_id, &dead);
        }
    }

    /// G15 — đẩy một sự kiện soạn thảo tới mọi peer đang mở tệp (kind =
    /// ops / saved / snap / reset; payload do web_docs dựng sẵn). Cùng một
    /// hình thái "event + file_id" như chat — không kênh riêng song song.
    pub fn publish_doc(&self, file_id: Uuid, payload: Value) {
        let event = HubEvent {
            name: "doc",
            data: payload.to_string(),
        };
        let mut dead: Vec<u64> = vec![];
        {
            let rooms = self.lock();
            let Some(room) = rooms.get(&file_id) else {
                return;
            };
            if room.scope != Scope::Doc {
                return;
            }
            for (conn, peer) in room.peers.iter() {
                // V2-47: Full không đuổi peer đang sống.
                if matches!(
                    peer.tx.try_send(event.clone()),
                    Err(mpsc::error::TrySendError::Closed(_))
                ) {
                    dead.push(*conn);
                }
            }
        }
        if !dead.is_empty() {
            self.drop_peers(file_id, &dead);
        }
    }

    fn publish(&self, table_id: Uuid, name: &'static str, payload: impl Fn(Uuid) -> Value) {
        let mut dead: Vec<(Uuid, u64)> = vec![];
        {
            let rooms = self.lock();
            for (view_id, room) in rooms.iter() {
                // Chỉ room view của đúng bảng; room chat không nhận sự kiện bảng.
                if room.scope != Scope::View(table_id) {
                    continue;
                }
                let event = HubEvent {
                    name,
                    data: payload(*view_id).to_string(),
                };
                for (conn, peer) in room.peers.iter() {
                    // V2-47: chỉ Closed (trình duyệt đã rời) — Full nghĩa là
                    // client tụt hậu >128 sự kiện, kênh vẫn sống, sẽ hút kịp.
                    if matches!(
                        peer.tx.try_send(event.clone()),
                        Err(mpsc::error::TrySendError::Closed(_))
                    ) {
                        dead.push((*view_id, *conn));
                    }
                }
            }
        }
        if !dead.is_empty() {
            let mut rooms = self.lock();
            for (view_id, conn) in dead {
                if let Some(room) = rooms.get_mut(&view_id) {
                    if room.peers.remove(&conn).is_some() {
                        let event = presence_event(room);
                        for p in room.peers.values() {
                            let _ = p.tx.try_send(event.clone());
                        }
                    }
                }
            }
        }
    }

    /// Gỡ các peer đã rời khỏi một room rồi báo presence cho người còn lại.
    fn drop_peers(&self, key: Uuid, dead: &[u64]) {
        let mut rooms = self.lock();
        if let Some(room) = rooms.get_mut(&key) {
            let mut changed = false;
            for conn in dead {
                if room.peers.remove(conn).is_some() {
                    changed = true;
                }
            }
            if changed {
                let event = presence_event(room);
                for p in room.peers.values() {
                    let _ = p.tx.try_send(event.clone());
                }
            }
        }
    }

    /// Quét định kỳ: ping mọi peer, peer nào đã đóng (tab tắt, mạng đứt) thì
    /// gỡ ra và báo presence cho người còn lại; phòng trống thì xoá hẳn.
    pub fn sweep(&self) {
        let mut changed: Vec<Uuid> = vec![];
        {
            let mut rooms = self.lock();
            rooms.retain(|view_id, room| {
                let before = room.peers.len();
                let ping = HubEvent {
                    name: "ping",
                    data: "{}".to_owned(),
                };
                room.peers
                    .retain(|_, peer| peer.tx.try_send(ping.clone()).is_ok());
                if room.peers.len() != before && !room.peers.is_empty() {
                    changed.push(*view_id);
                }
                !room.peers.is_empty()
            });
        }
        if !changed.is_empty() {
            let rooms = self.lock();
            for view_id in changed {
                if let Some(room) = rooms.get(&view_id) {
                    let event = presence_event(room);
                    for p in room.peers.values() {
                        let _ = p.tx.try_send(event.clone());
                    }
                }
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Room>> {
        // Chỉ giữ mutex cho thao tác bộ nhớ không await — không kẹt async.
        self.rooms.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Vòng quét hub chạy nền: mỗi 3 giây một lần.
pub async fn sweep_loop(hub: Arc<Hub>) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        hub.sweep();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(n: u8) -> (Uuid, String, String) {
        (Uuid::new_v4(), format!("user{n}"), format!("Người {n}"))
    }

    fn drain(rx: &mut mpsc::Receiver<HubEvent>) -> Vec<HubEvent> {
        let mut out = vec![];
        while let Ok(e) = rx.try_recv() {
            out.push(e);
        }
        out
    }

    #[test]
    fn hello_rồi_presence_khi_người_thứ_hai_vào() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let (_, mut rx1) = hub
            .join(Uuid::new_v4(), Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        let events1 = drain(&mut rx1);
        assert!(events1.iter().any(|e| e.name == "hello"));

        let view = Uuid::new_v4();
        let (_, mut rx2) = hub
            .join(view, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        let (_, mut rx1b) = hub
            .join(view, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        let events2 = drain(&mut rx2);
        // Người vào sau cùng nhận hello, người trước nhận presence báo người mới.
        assert!(events2.iter().any(|e| e.name == "hello"));
        assert!(drain(&mut rx1b).iter().any(|e| e.name == "presence"));
    }

    #[test]
    fn publish_record_chỉ_tới_view_cùng_bảng() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let table = Uuid::new_v4();
        let view_a = Uuid::new_v4();
        let view_b = Uuid::new_v4();
        let view_khac = Uuid::new_v4();
        let (_, mut rxa) = hub
            .join(view_a, table, uid, &uname, &dname)
            .expect("phòng chưa chật");
        let (_, mut rxb) = hub
            .join(view_b, table, uid, &uname, &dname)
            .expect("phòng chưa chật");
        let (_, mut rxk) = hub
            .join(view_khac, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        drain(&mut rxa);
        drain(&mut rxb);
        drain(&mut rxk);

        let record = Uuid::new_v4();
        hub.publish_record(table, "updated", Some(record), uid, &uname);
        assert!(drain(&mut rxa)
            .iter()
            .any(|e| e.name == "record" && e.data.contains(&record.to_string())));
        assert!(drain(&mut rxb)
            .iter()
            .any(|e| e.name == "record" && e.data.contains(&record.to_string())));
        assert!(!drain(&mut rxk).iter().any(|e| e.name == "record"));
    }

    #[test]
    fn set_editing_báo_presence_với_bản_ghi_đang_sửa() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let view = Uuid::new_v4();
        let (conn, mut rx) = hub
            .join(view, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        drain(&mut rx);

        let rec = Uuid::new_v4();
        assert!(hub.set_editing(view, conn, uid, Some(rec)).is_some());
        let events = drain(&mut rx);
        let presence = events
            .iter()
            .find(|e| e.name == "presence")
            .expect("có presence");
        assert!(presence.data.contains(&rec.to_string()));

        // Kết nối lạ bị bỏ qua, không panic.
        assert!(hub.set_editing(view, conn + 999, uid, None).is_none());
    }

    #[test]
    fn sweep_gỡ_peer_đã_đóng() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let view = Uuid::new_v4();
        let (_, mut rx1) = hub
            .join(view, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        let (conn2, rx2) = hub
            .join(view, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        drop(rx2); // đóng tab của peer 2
        hub.sweep();

        // Peer 1 còn lại và nhận presence không còn peer 2.
        let events = drain(&mut rx1);
        assert!(events.iter().any(|e| e.name == "presence"));
        let left = hub.lock().get(&view).map(|r| r.peers.len()).unwrap_or(0);
        assert_eq!(left, 1);
        assert!(hub.set_editing(view, conn2, uid, None).is_none());
    }

    #[test]
    fn chat_join_và_publish_message() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let room = Uuid::new_v4();
        let (_, mut rx) = hub
            .join_chat(room, uid, &uname, &dname)
            .expect("phòng chưa chật");
        assert!(drain(&mut rx).iter().any(|e| e.name == "hello"));

        let msg = Uuid::new_v4();
        hub.publish_chat(room, "created", msg, uid, &uname);
        let events = drain(&mut rx);
        let ev = events
            .iter()
            .find(|e| e.name == "message")
            .expect("có message");
        assert!(ev.data.contains(&msg.to_string()));
    }

    #[test]
    fn publish_chat_không_chảy_sang_view_và_ngược_lại() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let table = Uuid::new_v4();
        let view = Uuid::new_v4();
        let chat = Uuid::new_v4();
        // Cùng người mở cả view và phòng chat — hai room tách biệt.
        let (_, mut rxv) = hub
            .join(view, table, uid, &uname, &dname)
            .expect("phòng chưa chật");
        let (_, mut rxc) = hub
            .join_chat(chat, uid, &uname, &dname)
            .expect("phòng chưa chật");
        drain(&mut rxv);
        drain(&mut rxc);

        // Bảng đổi: phòng chat không nhận; room chat trùng key với view_id
        // giả định cũng không nhận vì scope khác.
        let rec = Uuid::new_v4();
        hub.publish_record(table, "updated", Some(rec), uid, &uname);
        assert!(!drain(&mut rxc).iter().any(|e| e.name == "record"));
        assert!(drain(&mut rxv).iter().any(|e| e.name == "record"));

        // Chat đổi: view không nhận.
        let msg = Uuid::new_v4();
        hub.publish_chat(chat, "created", msg, uid, &uname);
        assert!(!drain(&mut rxv).iter().any(|e| e.name == "message"));
        assert!(drain(&mut rxc).iter().any(|e| e.name == "message"));
    }

    #[test]
    fn set_typing_báo_presence_cho_phòng_chat() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let room = Uuid::new_v4();
        let (conn, mut rx) = hub
            .join_chat(room, uid, &uname, &dname)
            .expect("phòng chưa chật");
        drain(&mut rx);

        assert!(hub.set_typing(room, conn, uid, true).is_some());
        let events = drain(&mut rx);
        let presence = events
            .iter()
            .find(|e| e.name == "presence")
            .expect("có presence");
        assert!(presence.data.contains("\"typing\":true"));

        // Gõ tiếp khi vẫn đang gõ: không đổi trạng thái, không phát thêm.
        assert!(hub.set_typing(room, conn, uid, true).is_none());
        // Ngừng gõ: presence trở lại false.
        assert!(hub.set_typing(room, conn, uid, false).is_some());
        let events = drain(&mut rx);
        let presence = events
            .iter()
            .find(|e| e.name == "presence")
            .expect("có presence");
        assert!(presence.data.contains("\"typing\":false"));

        // Kết nối lạ bị bỏ qua, không panic.
        assert!(hub.set_typing(room, conn + 999, uid, true).is_none());
    }

    #[test]
    fn doc_presence_màu_con_trỏ_và_sự_kiện_chỉ_đến_room_doc() {
        let hub = Hub::default();
        let (uid, uname, dname) = user(1);
        let file = Uuid::new_v4();
        let (conn, mut rx) = hub
            .join_doc(file, uid, &uname, &dname)
            .expect("phòng chưa chật");
        let hello = drain(&mut rx)
            .into_iter()
            .find(|e| e.name == "hello")
            .expect("có hello");
        // Màu ổn định xuất hiện trong hello và trùng bảng màu.
        assert!(hello.data.contains("color"));
        assert_eq!(peer_color(uid), peer_color(uid));

        // Con trỏ cập nhật qua presence, neo bằng id phần tử.
        assert!(hub
            .set_cursor(file, conn, uid, Some("ab:12".into()), Some("ab:15".into()))
            .is_some());
        let events = drain(&mut rx);
        let presence = events
            .iter()
            .find(|e| e.name == "presence")
            .expect("có presence");
        assert!(presence.data.contains("\"a\":\"ab:12\""));
        // Trùng vị trí: không phát thêm.
        assert!(hub
            .set_cursor(file, conn, uid, Some("ab:12".into()), Some("ab:15".into()))
            .is_none());
        // Mạo danh qua kết nối lạ: bị bỏ qua.
        assert!(hub
            .set_cursor(file, conn + 99, uid, Some("0:0".into()), Some("0:0".into()))
            .is_none());

        // Sự kiện doc đến room doc, không chảy sang view khác (dùng uuid
        // khác — cùng key sẽ đè room trong map, như mọi room của hub).
        let view_khac = Uuid::new_v4();
        let (_, mut rxv) = hub
            .join(view_khac, Uuid::new_v4(), uid, &uname, &dname)
            .expect("phòng chưa chật");
        drain(&mut rxv);
        hub.publish_doc(
            file,
            serde_json::json!({"event": "doc.ops", "file_id": file, "rows": []}),
        );
        assert!(drain(&mut rx).iter().any(|e| e.name == "doc"));
        assert!(!drain(&mut rxv).iter().any(|e| e.name == "doc"));
    }
}
