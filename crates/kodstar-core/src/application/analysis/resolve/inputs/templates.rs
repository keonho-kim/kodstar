// Purpose: 명시적인 렌더링 대상·경로와 컴포넌트 후보를 해석한다.
// Pattern: Reference Resolver.
// Usage: 입력 라우터가 템플릿 참조 종류와 원래 표기를 전달한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/inputs.rs, crates/kodstar-core/src/application/analysis/resolve/razor.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;

impl Lookup<'_, '_> {
    pub(super) fn template_input(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        kind: &str,
        value: &str,
    ) -> Result<bool> {
        match kind {
            "@livewire-component" => {
                self.external_target(&format!("livewire:component:{value}"))?;
                self.rule = "explicit_livewire_component";
                self.reason = Some("component registration and PHP owner are not established");
            }
            "@livewire-action" => {
                self.rule = "explicit_livewire_action";
                self.reason = Some("Livewire action has no established component owner");
            }
            "@blade-view" => {
                self.rule = "explicit_blade_view";
                self.reason =
                    Some("Blade view is dynamic or uses an unsupported registration/path");
            }
            "@route" => {
                self.external_target(&format!("route:{value}"))?;
                self.rule = "static_route_declaration";
            }
            "@component" | "@island" => {
                let tag = value;
                let name =
                    if context.path.extension().is_some_and(|s| s == "vue") && tag.contains('-') {
                        let mut name = String::with_capacity(tag.len());
                        for part in tag.split('-') {
                            let mut characters = part.chars();
                            if let Some(first) = characters.next() {
                                name.extend(first.to_uppercase());
                                name.extend(characters);
                            }
                        }
                        name
                    } else {
                        tag.to_owned()
                    };
                self.expression(context, scope, position, &name, 0)?;
                self.razor_component_file(context, tag)?;
                if kind == "@island" {
                    self.rule = "hydrated_component";
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
