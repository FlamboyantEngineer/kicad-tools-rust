//! Lifecycle of a project's GUI editors. KiCad's `OpenDocument` and `CloseDocument`
//! commands only apply to headless servers. A desktop host supplies scoped window
//! operations and confirms each result before this module requests the next step.

/// An editor in one specific project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// Project manager.
    Project,
    /// Root schematic.
    Schematic,
    /// Board editor.
    Pcb,
    /// Symbol library editor.
    Symbol,
    /// Footprint library editor.
    Footprint,
}

impl Window {
    /// The four editor windows, with child editors before their parents.
    pub const EDITORS: [Self; 4] = [Self::Symbol, Self::Footprint, Self::Schematic, Self::Pcb];

    /// The English command in the project manager's Tools menu.
    pub const fn menu(self) -> Option<&'static str> {
        match self {
            Self::Project => None,
            Self::Schematic => Some("Schematic Editor"),
            Self::Pcb => Some("PCB Editor"),
            Self::Symbol => Some("Symbol Editor"),
            Self::Footprint => Some("Footprint Editor"),
        }
    }
}

/// A user-authorized operation on a window or the entire project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Open only if missing.
    Open,
    /// Save current edits, including changes made outside the host.
    Save,
    /// Save and close.
    Close,
    /// Save and close, then open again.
    Reopen,
}

/// A single operation in a project lifecycle. The host must validate the target
/// again before acting and report an error if it cannot verify the outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Launch or reuse this editor.
    Open(Window),
    /// Save if modified and verify the editor is clean.
    Save(Window),
    /// Close normally, refusing dirty or ambiguous windows.
    Close(Window),
}

/// Plan the operation from a snapshot of the windows in one verified project.
/// All saves precede any close. Callers must stop on the first error. Reopening
/// a manager restores just its previously open editors, in parent-first order.
pub fn plan(target: Window, action: Action, open: &[Window]) -> Vec<Step> {
    if action == Action::Open {
        return if open.contains(&target) {
            Vec::new()
        } else {
            vec![Step::Open(target)]
        };
    }
    let project = target == Window::Project;
    let editors = Window::EDITORS
        .into_iter()
        .filter(|w| open.contains(w) && (project || *w == target));
    let mut steps: Vec<_> = editors.clone().map(Step::Save).collect();
    if action == Action::Save {
        return steps;
    }
    steps.extend(editors.clone().map(Step::Close));
    if project && open.contains(&target) {
        steps.push(Step::Close(target));
    }
    if action == Action::Reopen {
        steps.push(Step::Open(target));
        if project {
            steps.extend(editors.rev().map(Step::Open));
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::{Action, Step, Window, plan};

    // KT-LIVE-12.1
    #[test]
    fn a_single_editor_leaves_the_rest_alone() {
        let editors = Window::EDITORS;
        for window in editors {
            assert_eq!(plan(window, Action::Open, &editors), [] as [Step; 0]);
            assert_eq!(plan(window, Action::Close, &[]), [] as [Step; 0]);
            assert_eq!(plan(window, Action::Reopen, &[]), [Step::Open(window)]);
            assert_eq!(
                plan(window, Action::Reopen, &editors),
                [Step::Save(window), Step::Close(window), Step::Open(window)]
            );
        }
    }

    // KT-LIVE-12.2
    #[test]
    fn project_saves_all_editors_before_closing_and_restores_only_open_ones() {
        use Window::{Pcb, Project, Symbol};
        let windows = [Project, Pcb, Symbol];
        assert_eq!(
            plan(Project, Action::Save, &windows),
            [Step::Save(Symbol), Step::Save(Pcb)]
        );
        assert_eq!(
            plan(Project, Action::Reopen, &windows),
            [
                Step::Save(Symbol),
                Step::Save(Pcb),
                Step::Close(Symbol),
                Step::Close(Pcb),
                Step::Close(Project),
                Step::Open(Project),
                Step::Open(Pcb),
                Step::Open(Symbol)
            ]
        );
    }
}
