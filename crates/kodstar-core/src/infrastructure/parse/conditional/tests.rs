// Purpose: 조건 정규화·모순·희소 조합 저장과 실제 코드 영역 coverage 검증.
// Pattern: Unit Test.
// Usage: parser의 조건부 계획을 I/O 없이 검사.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs.

use super::*;

#[test]
fn equivalent_conditions_share_atoms_without_comment_or_spacing_noise() -> Result<()> {
    assert_eq!(parse("defined (A) /* note */", 0)?, parse("defined(A)", 0)?);
    assert_eq!(parse("A > 2 // note", 0)?, parse("A>2", 0)?);
    assert_ne!(parse("definedFoo", 0)?, parse("defined(Foo)", 0)?);
    let condition = parse("defined(A) && !defined(A)", 0)?;
    assert!(condition.witness(&Cancellation::default())?.is_none());
    Ok(())
}

#[test]
fn shared_names_keep_many_independent_choices_within_a_small_budget() -> Result<()> {
    let source = (0..64)
        .map(|i| format!("#if OPTION_{i}\nvoid f{i}() {{}}\n#endif\n"))
        .collect::<String>();
    let cancel = Cancellation::default();
    let plan = Plan::new(Language::C, source.as_bytes(), 65536, &cancel)?.unwrap();
    let mut coverage = plan.coverage(&cancel)?;
    assert!(!coverage.complete());
    let mut choices = plan.projections(&cancel);
    let mut count = 0;
    while let Some(projection) = choices.next_active(&coverage, count != 0)? {
        coverage.record(&projection);
        count += 1;
    }
    assert_eq!(count, 2);
    assert!(coverage.complete());
    Ok(())
}

#[test]
fn long_else_if_chains_fail_with_a_limit_instead_of_growing_recursive_state() {
    let source = format!("#if FIRST\n{}#endif\n", "#elif NEXT\n".repeat(129));
    let result = Plan::new(
        Language::C,
        source.as_bytes(),
        1048576,
        &Cancellation::default(),
    );
    assert!(matches!(result, Err(error) if error.kind == ErrorKind::Limit));
}

#[test]
fn quoted_operators_and_parentheses_do_not_change_boolean_structure() -> Result<()> {
    assert!(matches!(
        parse("'(' == '(' || FEATURE", 0)?.as_ref(),
        Expr::Or(_, _)
    ));
    assert!(matches!(
        parse("VALUE == '||' && FEATURE", 0)?.as_ref(),
        Expr::And(_, _)
    ));
    assert_eq!(parse("('(' == '(')", 0)?, parse("'(' == '('", 0)?);
    Ok(())
}

#[test]
fn independent_branches_inside_a_header_guard_share_two_covering_choices() -> Result<()> {
    let source = (0..1152)
        .map(|i| format!("#if OPTION_{i}\nvoid f{i}() {{}}\n#else\nvoid g{i}() {{}}\n#endif\n"))
        .collect::<String>();
    let source = format!("#ifndef FEATURE_HEADER\n#define FEATURE_HEADER\n{source}#endif\n");
    let cancel = Cancellation::default();
    let plan = Plan::new(Language::C, source.as_bytes(), 1048576, &cancel)?.unwrap();
    let mut coverage = plan.coverage(&cancel)?;
    let mut choices = plan.projections(&cancel);
    let mut count = 0;
    while let Some(projection) = choices.next_active(&coverage, count != 0)? {
        coverage.record(&projection);
        count += 1;
    }
    assert_eq!(count, 2);
    assert!(coverage.complete());
    Ok(())
}

#[test]
fn guarded_code_and_shared_names_keep_independent_configurations() -> Result<()> {
    let cancel = Cancellation::default();
    for (body, later) in [
        ("#define FLAG 1\nvoid extra(void);", ""),
        ("#define FLAG ((Word) compute())", ""),
        ("#define FLAG(x) 7", ""),
        ("#define DIFFERENT 7", ""),
        (
            "#define FLAG 7",
            "#ifdef FLAG\nvoid consumer(void);\n#endif\n",
        ),
    ] {
        let source = format!(
            "#ifndef HEADER\n#define HEADER\n#ifndef FLAG\n{body}\n#endif\n\
             #ifndef OTHER\n#define OTHER 1\n#endif\n{later}#endif\n"
        );
        let input = source.as_bytes();
        let plan = Plan::new(Language::C, input, 65536, &cancel)?.unwrap();
        let coverage = plan.coverage(&cancel)?;
        let mut choices = plan.projections(&cancel);
        let mut found = false;
        while let Some(view) = choices.next_active(&coverage, false)? {
            let mut buffer = projection::Buffer::new(&plan, input);
            buffer.select(&view, &cancel)?;
            let text = std::str::from_utf8(buffer.view().source).unwrap();
            if text.contains(body) && !text.contains("#define OTHER") {
                found = true;
                break;
            }
        }
        assert!(found, "{source}");
    }
    Ok(())
}

#[test]
fn mixed_independent_switches_keep_every_live_declaration() -> Result<()> {
    let source = (0..300)
        .map(|i| format!("#if A_{i} && !B_{i}\nvoid g{i}();\n#else\nvoid f{i}();\n#endif\n"))
        .collect::<String>();
    let input = source.as_bytes();
    let cancel = Cancellation::default();
    let plan = Plan::new(Language::C, input, 1048576, &cancel)?.unwrap();
    let mut coverage = plan.coverage(&cancel)?;
    let mut choices = plan.projections(&cancel);
    let mut seen = std::collections::HashSet::new();
    let mut buffer = projection::Buffer::new(&plan, input);
    while let Some(view) = choices.next_active(&coverage, !seen.is_empty())? {
        buffer.select(&view, &cancel)?;
        for line in std::str::from_utf8(buffer.view().source)
            .unwrap()
            .lines()
            .filter(|s| s.starts_with("void "))
        {
            seen.insert(line.to_owned());
        }
        coverage.record(&view);
    }
    assert_eq!(seen.len(), 600);
    assert!(coverage.complete());
    Ok(())
}

#[test]
fn a_configuration_error_alone_adds_no_declarations_but_live_code_still_needs_coverage()
-> Result<()> {
    let cancel = Cancellation::default();
    for (alternative, complete) in [
        ("#error unsupported", true),
        ("#error unsupported\nint other(void);", false),
    ] {
        let code = format!("#if ENABLED\nint run(void);\n#else\n{alternative}\n#endif\n");
        let plan = Plan::new(Language::C, code.as_bytes(), 65536, &cancel)?.expect("conditional");
        let mut coverage = plan.coverage(&cancel)?;
        coverage.record(&plan.active(&Values::new(), true, &cancel)?);
        assert_eq!(coverage.complete(), complete);
    }
    Ok(())
}

#[test]
fn inactive_literal_arms_keep_line_offsets_and_never_consume_a_live_sibling() -> Result<()> {
    let source=b"// continued \\\n#if 0\nint keep;\n#if 0\n}\n#if PLATFORM\nbad tokens\n#endif\n#else\nint good;\n#endif\n#if 0\nunterminated\n";
    let marked = directives::inactive(source, &Cancellation::default())?;
    let expected = String::from_utf8_lossy(source);
    assert_eq!(marked.len(), source.len());
    for word in ["int keep", "int good", "unterminated"] {
        let start = expected.find(word).unwrap();
        assert_eq!(&marked[start..start + word.len()], word.as_bytes());
    }
    assert!(!marked.contains(&b'}'));
    assert!(!marked.windows(3).any(|w| w == b"bad"));
    Ok(())
}
