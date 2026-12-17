//! G15 — CRDT văn bản thuần Rust cho soạn thảo Markdown cộng tác.
//!
//! Mô hình: RGA (Replicated Growable Array) — mỗi ký tự là một phần tử mang
//! danh tính toàn cục duy nhất `(site, counter)`, chèn sau một phần tử cha,
//! xoá bằng mộ (tombstone) để phần tử chèn sau nó vẫn định vị được. Tập thao
//! tác giữ nhỏ đúng như roadmap: **chèn** (một run nhiều ký tự),
//! **xoá** (một run liên tiếp) và **nhảy con trỏ** — con trỏ là presence
//! thời gian thực qua hub G7 (`realtime.rs`), không lưu bền nên không nằm
//! trong module này.
//!
//! Hội tụ không phụ thuộc thứ tự mạng: con của cùng một cha sắp theo id
//! giảm dần `(counter, site)`, mộ không bao giờ rời cây — hai replica nhận
//! cùng một tập thao tác bất kể thứ tự sẽ đi ra cùng một cây, cùng một phép
//! duyệt DFS, cùng một văn bản. Thứ tự giao hàng có tính nhân quả nhờ một
//! relay duy nhất (server phát lại theo id tăng dần) và client chỉ chèn sau
//! phần tử mình đã thấy.
//!
//! Ai giữ replica nào:
//! - **Server** (tệp thường): xác thực thao tác lúc nhận (op hỏng không vào
//!   nhật ký) và nén `doc_ops` thành ảnh chụp — module `web_docs.rs`.
//! - **Trình duyệt** (mọi tệp, bắt buộc với tệp E2EE): bản mirror cùng thuật
//!   toán trong `static/js/doc.js` — server không đọc được nội dung tệp E2EE
//!   nên không thể dựng replica thay client.
//! - **Smoke test**: bản mirror Python trong `scripts/smoke_g15.sh` đóng vai
//!   hai "trình duyệt" curl, gõ chéo nhau rồi kiểm tra hội tụ.
//!
//! Định dạng dây (client ↔ server, lưu trong `doc_ops.payload`):
//! - chèn: `{"t":"i","p":"site:counter","id":"site:counter","s":"run"}`
//! - xoá:  `{"t":"d","id":"site:counter","n":số_phần_tử}`
//! - ảnh chụp: `{"t":"snap","els":[[id, ký_tự, mộ, id_cha], …]}` theo thứ tự
//!   duyệt DFS — giữ nguyên cha để ảnh chụp không đổi hình dạng cây.

use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;

/// Danh tính một phần tử: site (định danh người gõ / replica, khác 0) và
/// counter tăng dần của site đó. Gốc ảo `ROOT` (site 0, counter 0) là cha của
/// ký tự đầu tiên.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct OpId {
    pub site: u64,
    pub counter: u64,
}

pub const ROOT: OpId = OpId {
    site: 0,
    counter: 0,
};

impl OpId {
    pub fn new(site: u64, counter: u64) -> Self {
        OpId { site, counter }
    }

    /// Dạng dây "site:counter" (site viết hex cho gọn).
    pub fn to_wire(self) -> String {
        format!("{:x}:{}", self.site, self.counter)
    }

    /// Đọc lại từ dạng dây; sai định dạng trả None.
    pub fn from_wire(s: &str) -> Option<Self> {
        let (site, counter) = s.split_once(':')?;
        Some(OpId {
            site: u64::from_str_radix(site, 16).ok()?,
            counter: counter.parse().ok()?,
        })
    }
}

impl fmt::Display for OpId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_wire())
    }
}

/// Một phần tử trong cây: ký tự, mộ, cha, và danh sách con sắp giảm dần.
/// Công khai vì đi qua biên `walk` (closure đọc trực tiếp các trường).
#[derive(Clone, Debug)]
pub struct Elem {
    pub ch: char,
    pub dead: bool,
    pub parent: OpId,
    /// Con sắp giảm dần theo `OpId` — chèn bằng tìm vị trí nhị phân.
    pub children: Vec<OpId>,
}

/// Một replica RGA.
#[derive(Clone, Debug, Default)]
pub struct Rga {
    els: HashMap<OpId, Elem>,
    /// Con của gốc ảo, cũng sắp giảm dần.
    root: Vec<OpId>,
}

/// Kết quả áp một thao tác.
#[derive(PartialEq, Eq, Debug)]
pub enum Applied {
    /// Thao tác đã đổi trạng thái cây (chèn mới / mộ mới).
    Yes,
    /// Thao tác trùng — đã từng áp (retransmit), bỏ qua an toàn.
    Dup,
}

/// Lỗi áp thao tác.
#[derive(PartialEq, Eq, Debug)]
pub enum CrdtErr {
    /// Cha chưa từng thấy — người gửi vi phạm nhân quả hoặc nội dung đã bị
    /// reset ngoài luồng; người gọi tự quyết (client đệm chờ, server từ chối).
    Pending,
    /// Payload không hợp lệ — từ chối và không đưa vào nhật ký.
    Malformed,
}

/// Thao tác dạng dây đã parse (serde tách theo trường "t").
#[derive(Deserialize, Debug)]
#[serde(tag = "t")]
pub enum WireOp {
    #[serde(rename = "i")]
    Ins { p: String, id: String, s: String },
    #[serde(rename = "d")]
    Del { id: String, n: u64 },
}

/// Giới hạn bảo vệ: run chèn / xoá một lần, tổng phần tử của một ảnh chụp.
pub const MAX_RUN: usize = 200_000;
pub const MAX_ELEMS: usize = 400_000;

/// Parse một payload dây (JSON object) thành WireOp.
pub fn parse_wire(payload: &str) -> Result<WireOp, CrdtErr> {
    serde_json::from_str::<WireOp>(payload).map_err(|_| CrdtErr::Malformed)
}

impl Rga {
    pub fn new() -> Self {
        Rga::default()
    }

    /// Số phần tử còn sống (độ dài văn bản hiện tại). Hiện chỉ unit test
    /// dùng trực tiếp — bản mirror client và smoke đọc cùng thông tin.
    #[allow(dead_code)]
    pub fn live_len(&self) -> usize {
        self.els.values().filter(|e| !e.dead).count()
    }

    /// Duyệt toàn cây theo thứ tự văn bản (DFS: cha trước con cả), mộ cũng
    /// được thăm — người gọi lọc theo nhu cầu. Duyệt lặp bằng stack để văn
    /// bản dài không tràn ngăn xếp.
    pub fn walk(&self, mut f: impl FnMut(OpId, &Elem)) {
        struct Frame<'a> {
            kids: &'a [OpId],
            idx: usize,
        }
        let mut stack = vec![Frame {
            kids: &self.root,
            idx: 0,
        }];
        while let Some(frame) = stack.last_mut() {
            let Some(&id) = frame.kids.get(frame.idx) else {
                stack.pop();
                continue;
            };
            frame.idx += 1;
            if let Some(el) = self.els.get(&id) {
                f(id, el);
                stack.push(Frame {
                    kids: &el.children,
                    idx: 0,
                });
            }
        }
    }

    /// Văn bản hiện tại: phần tử sống theo thứ tự duyệt. Bản mirror phía
    /// client và smoke dùng cùng phép duyệt này; server chỉ đọc khi test.
    #[allow(dead_code)]
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.live_len());
        self.walk(|_, e| {
            if !e.dead {
                out.push(e.ch);
            }
        });
        out
    }

    /// Chèn một run `s` bắt đầu tại `id` sau cha `p`: phần tử i của run có id
    /// (site, counter + i) và cha là phần tử liền trước trong run. Trả
    /// `Dup` nếu run này từng áp, `Pending` nếu cha chưa thấy.
    pub fn apply_ins(&mut self, p: OpId, id: OpId, s: &str) -> Result<Applied, CrdtErr> {
        let run = s.chars().count();
        if run == 0 || run > MAX_RUN {
            return Err(CrdtErr::Malformed);
        }
        if (run as u64).checked_add(id.counter).is_none() {
            return Err(CrdtErr::Malformed);
        }
        // Trùng hoàn toàn run đã áp: bỏ qua (idempotent).
        if self.els.contains_key(&id) {
            return Ok(Applied::Dup);
        }
        // Phần tử giữa run đã tồn tại mà phần tử đầu chưa: client sai hợp
        // đồng — từ chối hẳn thay vì ghi đè phá cây.
        for i in 1..run {
            if self
                .els
                .contains_key(&OpId::new(id.site, id.counter + i as u64))
            {
                return Err(CrdtErr::Malformed);
            }
        }
        if p != ROOT && !self.els.contains_key(&p) {
            return Err(CrdtErr::Pending);
        }
        // Móc phần tử đầu vào cha; phần còn lại xích vào nhau.
        for (i, ch) in s.chars().enumerate() {
            let cur = OpId::new(id.site, id.counter + i as u64);
            let parent = if i == 0 {
                p
            } else {
                OpId::new(id.site, id.counter + i as u64 - 1)
            };
            self.link_child(parent, cur);
            self.els.insert(
                cur,
                Elem {
                    ch,
                    dead: false,
                    parent,
                    children: vec![],
                },
            );
        }
        Ok(Applied::Yes)
    }

    /// Mộ hoá `n` phần tử liên tiếp của cùng một site bắt đầu tại `id`.
    /// Phần tử chưa từng thấy → Pending (không xảy ra khi giao hàng nhân
    /// quả). Cả run đã mộ sẵn = Dup.
    pub fn apply_del(&mut self, id: OpId, n: u64) -> Result<Applied, CrdtErr> {
        if n == 0 || n as usize > MAX_RUN {
            return Err(CrdtErr::Malformed);
        }
        let mut any_alive = false;
        for i in 0..n {
            let cur = OpId::new(
                id.site,
                id.counter.checked_add(i).ok_or(CrdtErr::Malformed)?,
            );
            match self.els.get_mut(&cur) {
                None => return Err(CrdtErr::Pending),
                Some(e) => {
                    any_alive |= !e.dead;
                    e.dead = true;
                }
            }
        }
        Ok(if any_alive {
            Applied::Yes
        } else {
            Applied::Dup
        })
    }

    /// Áp một thao tác dạng dây đã parse.
    pub fn apply(&mut self, op: &WireOp) -> Result<Applied, CrdtErr> {
        match op {
            WireOp::Ins { p, id, s } => match (OpId::from_wire(p), OpId::from_wire(id)) {
                (Some(p), Some(id)) if id.site != 0 && id.counter > 0 => self.apply_ins(p, id, s),
                _ => Err(CrdtErr::Malformed),
            },
            WireOp::Del { id, n } => match OpId::from_wire(id) {
                Some(id) if id.site != 0 => self.apply_del(id, *n),
                _ => Err(CrdtErr::Malformed),
            },
        }
    }

    /// Áp payload dây thô (JSON); lỗi parse → Malformed.
    pub fn apply_payload(&mut self, payload: &str) -> Result<Applied, CrdtErr> {
        self.apply(&parse_wire(payload)?)
    }

    fn link_child(&mut self, parent: OpId, child: OpId) {
        let kids = if parent == ROOT {
            &mut self.root
        } else {
            &mut self.els.get_mut(&parent).expect("cha đã kiểm tra").children
        };
        // Sắp giảm dần: mọi id lớn hơn child đứng trước nó.
        let at = kids.partition_point(|c| *c > child);
        kids.insert(at, child);
    }

    /// Ảnh chụp dạng dây: mọi phần tử theo thứ tự DFS kèm cha — nén không
    /// được đổi hình dạng cây, nếu không ảnh chụp và op sau nó hội tụ lệch
    /// nhau ở các replica còn giữ cây gốc.
    pub fn snapshot_json(&self) -> String {
        let mut rows: Vec<String> = Vec::with_capacity(self.els.len());
        self.walk(|id, e| {
            rows.push(format!(
                "[\"{}\",{},{},\"{}\"]",
                id.to_wire(),
                serde_json::to_string(&e.ch.to_string()).unwrap_or_else(|_| "\"?\"".into()),
                if e.dead { 1 } else { 0 },
                e.parent.to_wire(),
            ));
        });
        format!("{{\"t\":\"snap\",\"els\":[{}]}}", rows.join(","))
    }

    /// Dựng lại từ ảnh chụp dạng dây; lỗi bất kỳ → Malformed, không dựng dở.
    pub fn from_snapshot_json(payload: &str) -> Result<Self, CrdtErr> {
        #[derive(Deserialize)]
        struct Snap {
            els: Vec<Vec<serde_json::Value>>,
        }
        let snap: Snap = serde_json::from_str(payload).map_err(|_| CrdtErr::Malformed)?;
        if snap.els.len() > MAX_ELEMS {
            return Err(CrdtErr::Malformed);
        }
        let mut rga = Rga::new();
        for row in &snap.els {
            // [id, "ký tự", mộ, cha]
            if row.len() != 4 {
                return Err(CrdtErr::Malformed);
            }
            let id = OpId::from_wire(row[0].as_str().ok_or(CrdtErr::Malformed)?)
                .ok_or(CrdtErr::Malformed)?;
            let ch = row[1]
                .as_str()
                .filter(|s| s.chars().count() == 1)
                .and_then(|s| s.chars().next())
                .ok_or(CrdtErr::Malformed)?;
            let dead = row[2].as_i64() == Some(1);
            let parent = OpId::from_wire(row[3].as_str().ok_or(CrdtErr::Malformed)?)
                .ok_or(CrdtErr::Malformed)?;
            if id == ROOT || rga.els.contains_key(&id) {
                return Err(CrdtErr::Malformed);
            }
            if parent != ROOT && !rga.els.contains_key(&parent) {
                return Err(CrdtErr::Malformed);
            }
            rga.link_child(parent, id);
            rga.els.insert(
                id,
                Elem {
                    ch,
                    dead,
                    parent,
                    children: vec![],
                },
            );
        }
        Ok(rga)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(p: OpId, id: OpId, s: &str) -> String {
        format!(
            "{{\"t\":\"i\",\"p\":\"{}\",\"id\":\"{}\",\"s\":{}}}",
            p.to_wire(),
            id.to_wire(),
            serde_json::to_string(s).unwrap()
        )
    }

    fn del(id: OpId, n: u64) -> String {
        format!("{{\"t\":\"d\",\"id\":\"{}\",\"n\":{}}}", id.to_wire(), n)
    }

    #[test]
    fn chèn_run_và_xóa_giữ_thứ_tự() {
        let mut rga = Rga::new();
        assert_eq!(
            rga.apply_payload(&ins(ROOT, OpId::new(0xa1, 1), "Xin"))
                .unwrap(),
            Applied::Yes
        );
        assert_eq!(
            rga.apply_payload(&ins(OpId::new(0xa1, 3), OpId::new(0xa1, 4), " chào"))
                .unwrap(),
            Applied::Yes
        );
        assert_eq!(rga.text(), "Xin chào");
        // Xoá 3 phần tử của run " ch" + "à"… mộ " ch" (3 phần tử 4..6).
        rga.apply_payload(&del(OpId::new(0xa1, 4), 3)).unwrap();
        assert_eq!(rga.text(), "Xinào");
        // Trùng thao tác: idempotent.
        assert_eq!(
            rga.apply_payload(&del(OpId::new(0xa1, 4), 3)).unwrap(),
            Applied::Dup
        );
        assert_eq!(rga.text(), "Xinào");
    }

    #[test]
    fn chèn_sau_ký_tự_đã_mộ_vẫn_đúng_chỗ() {
        let mut a = Rga::new();
        a.apply_payload(&ins(ROOT, OpId::new(1, 1), "ab")).unwrap();
        a.apply_payload(&del(OpId::new(1, 1), 1)).unwrap(); // mộ "a"
                                                            // Chèn sau "a" đã mộ: "x" là con cuối của a → đứng trước "b".
        a.apply_payload(&ins(OpId::new(1, 1), OpId::new(2, 1), "x"))
            .unwrap();
        assert_eq!(a.text(), "xb");
        // Replica khác chưa biết lệnh xoá — vẫn đặt "x" đúng chỗ.
        let mut b = Rga::new();
        b.apply_payload(&ins(ROOT, OpId::new(1, 1), "ab")).unwrap();
        b.apply_payload(&ins(OpId::new(1, 1), OpId::new(2, 1), "x"))
            .unwrap();
        assert_eq!(b.text(), "axb");
        // B áp xoá sau cùng — hội tụ với A.
        b.apply_payload(&del(OpId::new(1, 1), 1)).unwrap();
        assert_eq!(a.text(), b.text());
    }

    #[test]
    fn hai_site_gõ_cùng_chỗ_hội_tụ_không_phụ_thu_thứ_tự() {
        let op1 = ins(ROOT, OpId::new(0xaa, 1), "A");
        let op2 = ins(ROOT, OpId::new(0xbb, 1), "B");
        let mut x = Rga::new();
        x.apply_payload(&op1).unwrap();
        x.apply_payload(&op2).unwrap();
        let mut y = Rga::new();
        y.apply_payload(&op2).unwrap();
        y.apply_payload(&op1).unwrap();
        // Cùng cha (gốc): con id lớn hơn đứng trước.
        assert_eq!(x.text(), y.text());
        assert_eq!(x.text(), "BA");
    }

    #[test]
    fn cha_chưa_thấy_thì_pending() {
        let mut rga = Rga::new();
        let e = rga.apply_payload(&ins(OpId::new(9, 9), OpId::new(1, 1), "x"));
        assert_eq!(e.unwrap_err(), CrdtErr::Pending);
    }

    #[test]
    fn payload_hỏng_từ_chối() {
        let mut rga = Rga::new();
        assert_eq!(
            rga.apply_payload("không phải json").unwrap_err(),
            CrdtErr::Malformed
        );
        assert_eq!(rga.apply_payload("{}").unwrap_err(), CrdtErr::Malformed);
        // site 0 là gốc — không được làm id phần tử.
        assert_eq!(
            rga.apply_payload(&ins(ROOT, OpId::new(0, 1), "x"))
                .unwrap_err(),
            CrdtErr::Malformed
        );
        // run rỗng.
        assert_eq!(
            rga.apply_payload(&ins(ROOT, OpId::new(1, 1), ""))
                .unwrap_err(),
            CrdtErr::Malformed
        );
    }

    #[test]
    fn ảnh_chụp_khép_vòng_giữ_nguyên_cây() {
        let mut rga = Rga::new();
        rga.apply_payload(&ins(ROOT, OpId::new(0xa1, 1), "hello"))
            .unwrap();
        rga.apply_payload(&ins(ROOT, OpId::new(0xb2, 1), "OH"))
            .unwrap();
        rga.apply_payload(&del(OpId::new(0xa1, 2), 2)).unwrap(); // mộ "ll"
        let snap = rga.snapshot_json();
        let mut copy = Rga::from_snapshot_json(&snap).unwrap();
        assert_eq!(copy.text(), rga.text());
        // Chèn sau phần tử đã mộ trên bản sao: cùng kết quả trên bản gốc.
        let op = ins(OpId::new(0xa1, 2), OpId::new(0xc3, 7), "XY");
        rga.apply_payload(&op).unwrap();
        copy.apply_payload(&op).unwrap();
        assert_eq!(copy.text(), rga.text());
        // Ảnh chụp hỏng: từ chối toàn bộ.
        assert!(Rga::from_snapshot_json("{\"t\":\"snap\",\"els\":[[\"zz:1\"]]}").is_err());
    }

    /// PRNG xorshift64 tự viết — không thêm dependency, seed cho lặp lại được.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next() % n as u64) as usize
            }
        }
    }

    /// Phần tử sống thứ pos (0-based) của văn bản — dùng làm cha khi fuzz.
    fn live_elem_at(rga: &Rga, pos: usize) -> OpId {
        let mut seen = 0;
        let mut found = ROOT;
        rga.walk(|id, e| {
            if found == ROOT && !e.dead {
                if seen == pos {
                    found = id;
                }
                seen += 1;
            }
        });
        found
    }

    /// Sinh một thao tác gõ ngẫu nhiên vào văn bản hiện tại của một site.
    /// Counter tăng theo độ dài run — luật mà mọi client phải giữ: id đầu
    /// của run kế tiếp nằm sau id cuối của run trước, không đè nhau.
    fn random_op(rng: &mut Rng, rga: &Rga, site: u64, counter: &mut u64) -> String {
        let live = rga.live_len();
        let pos = rng.below(live + 1);
        let parent = live_elem_at(rga, pos);
        if live == 0 || rng.next() % 3 != 2 {
            let len = 1 + rng.below(6);
            let s: String = (0..len)
                .map(|_| char::from(b'a' + (rng.next() % 26) as u8))
                .collect();
            *counter += 1;
            let start = *counter;
            *counter += (len - 1) as u64; // run chiếm counter start..start+len-1
            ins(parent, OpId::new(site, start), &s)
        } else {
            // Xoá một run liên tiếp thật sự: nhóm các phần tử cùng site có
            // counter liền kề (client thật cũng chỉ phát sinh được nhóm
            // như vậy từ vùng chọn), dài tối đa 3.
            let mut sorted: Vec<OpId> = vec![];
            rga.walk(|id, _| sorted.push(id));
            sorted.sort_by_key(|i| (i.site, i.counter));
            let idx = rng.below(sorted.len());
            let start = sorted[idx];
            let mut n = 1usize;
            while n < 3
                && idx + n < sorted.len()
                && sorted[idx + n].site == start.site
                && sorted[idx + n].counter == start.counter + n as u64
            {
                n += 1;
            }
            del(start, n as u64)
        }
    }

    #[test]
    fn fuzz_ba_replica_giao_hàng_loạn_thứ_tự_vẫn_hội_tụ() {
        for seed in 1..=60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut replicas: Vec<Rga> = vec![Rga::new(); 3];
            let mut counters = [0u64; 3];
            // Mỗi site gõ "mù": chỉ thấy op của chính mình, áp ngay tại chỗ
            // (gõ optimism) rồi xếp vào luồng phát của site đó.
            let mut streams: Vec<Vec<String>> = vec![vec![]; 3];
            for _ in 0..40 {
                let site = rng.below(3);
                let op = random_op(
                    &mut rng,
                    &replicas[site],
                    (site + 1) as u64,
                    &mut counters[site],
                );
                replicas[site].apply_payload(&op).unwrap();
                streams[site].push(op);
            }
            // Server relay: trộn ngẫu nhiên ba luồng nhưng giữ thứ tự trong
            // từng luồng (FIFO theo kết nối) — đúng hình thái thật của hệ
            // thống. Thứ tự trộn khác nhau qua seed; mỗi replica nhận cùng
            // một chuỗi phát.
            let mut order: Vec<(usize, usize)> = vec![]; // (site, index)
            let mut heads = [0usize; 3];
            let mut total: usize = streams.iter().map(|s| s.len()).sum();
            while total > 0 {
                let s = rng.below(3);
                if heads[s] < streams[s].len() {
                    order.push((s, heads[s]));
                    heads[s] += 1;
                    total -= 1;
                }
            }
            for rga in replicas.iter_mut() {
                for (s, oi) in &order {
                    // Op của chính mình đã áp khi gõ — replay cho ra Dup,
                    // kiểm tra luôn tính idempotent.
                    let r = rga.apply_payload(&streams[*s][*oi]);
                    assert!(r.is_ok(), "op phải áp được: {r:?} — seed {seed}");
                }
                // Hội tụ sau khi mọi op đến — kể cả khi op cục bộ đã nằm
                // trong cây từ lúc gõ, trước khi op của người khác đến.
            }
            let texts: Vec<String> = replicas.iter().map(|r| r.text()).collect();
            assert_eq!(texts[0], texts[1], "hội tụ 0-1, seed {seed}");
            assert_eq!(texts[0], texts[2], "hội tụ 0-2, seed {seed}");
            // Chạy lại toàn bộ chuỗi phát lần nữa: không đổi gì.
            for (s, oi) in &order {
                replicas[0].apply_payload(&streams[*s][*oi]).unwrap();
            }
            assert_eq!(
                replicas[0].text(),
                texts[0],
                "replay không đổi, seed {seed}"
            );
        }
    }
}
