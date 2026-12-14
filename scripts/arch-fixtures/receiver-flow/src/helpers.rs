// Cross-file helper returning a counted type.
use crate::editor::Editor;

pub fn shared_target<'a>(shell: &'a mut Shell) -> Option<&'a mut Editor> {
    shell.editor.as_mut()
}
