//! `strand toggle <path>` (S-ipc): an exported boolean flipped
//! (`Instance::toggle`), or a service's `rw` one, resolved as
//! `set.rs` resolves its path.

use serde_json::json;
use strand_core::flight;
use strand_core::ipc as proto;

use super::{Caller, Shell};

impl Shell {
    #[cold]
    #[inline(never)]
    pub(super) fn toggle_request(&mut self, from: Caller, path: &str) {
        let service = self
            .inst
            .get(path)
            .is_err()
            .then(|| self.toggle_service(path))
            .flatten();
        // (report review) A replay repeats a state's or a settings
        // field's; a service's write is its patch.
        let recorded = service.is_none();
        let r = service.unwrap_or_else(|| self.inst.toggle(path).map_err(|e| e.to_string()));
        let ans = match r {
            Ok(on) => {
                if recorded {
                    self.record_request(flight::request::TOGGLE, path, None);
                }
                self.forget_unheard(path);
                json!({"ok": true, "value": on})
            }
            Err(e) => proto::refused(e),
        };
        self.answer(from, ans);
    }

    /// The service field `path` flipped, the config's own service of
    /// that name first; `None` when `path` names no service's field.
    fn toggle_service(&self, path: &str) -> Option<Result<bool, String>> {
        use crate::services as svc;
        let rt = self.inst.runtime();
        let vm = self.inst.vm();
        if let Some(record) = svc::config_service(&vm.prog, path) {
            let types = &vm.prog.types;
            return Some(svc::toggle_field(types, record, &*vm.host, rt, types, path));
        }
        svc::is_service_path(path).then(|| match &self.real {
            Some(real) => real.toggle(rt, path),
            None => svc::toggle_with(svc::schema(), &*self.host, rt, &svc::schema().types, path),
        })
    }
}
