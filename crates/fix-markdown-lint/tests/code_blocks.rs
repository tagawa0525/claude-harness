//! 表の揃え直しが、コードの内容の表の形の行を整形しないこと（#99）。

use fix_markdown_lint::fix_markdown;

#[test]
fn a_table_shaped_row_in_a_fence_indented_in_a_list_item_is_left_alone() {
    let src = "10. step\n\n    ```text\n    | a | b |\n    | - | - |\n    | xxx | y |\n    ```\n";
    assert_eq!(fix_markdown(src), src);
}

#[test]
fn a_table_shaped_row_in_an_indented_code_block_is_left_alone() {
    let src = "text\n\n    | a | b |\n    | - | - |\n    | xxx | y |\n";
    assert_eq!(fix_markdown(src), src);
}

#[test]
fn an_indented_table_in_a_list_item_is_realigned_keeping_its_indent() {
    assert_eq!(
        fix_markdown("- item\n\n    | a | b |\n    | - | - |\n    | xxx | y |\n"),
        "- item\n\n    | a   | b |\n    | --- | - |\n    | xxx | y |\n"
    );
}

#[test]
fn a_table_in_a_blockquote_is_left_alone() {
    let src = "> | a | b |\n> | - | - |\n> | xxx | y |\n";
    assert_eq!(fix_markdown(src), src);
}

#[test]
fn backticks_in_a_top_level_indented_code_block_are_not_a_fence() {
    let src = "text\n\n    ```\n    let x = 1;\n    ```\n";
    assert_eq!(fix_markdown(src), src);
}

#[test]
fn an_indented_fence_line_inside_a_fence_does_not_close_it() {
    let src = "```text\n    ```\n| a | b |\n| - | - |\n| xxx | y |\n```\n";
    assert_eq!(fix_markdown(src), src);
}

#[test]
fn a_fence_in_a_list_item_without_a_language_gets_one_and_closes_at_its_indent() {
    assert_eq!(
        fix_markdown("- item\n\n    ```\n    let x = 1;\n    ```\n"),
        "- item\n\n    ```rust\n    let x = 1;\n    ```\n"
    );
}

#[test]
fn table_shaped_rows_indented_deeper_than_the_table_are_left_alone() {
    // 表の後ろの 4 桁以上深い字下げの行は、cmark-gfm が表を閉じて始める字下げしたコードブロック。字下げの違う行は
    // 揃えない
    let src = "text\n\n| a | b |\n| - | - |\n| xxx | y |\n    | c | d |\n    | - | - |\n    | eee | f |\n";
    assert_eq!(
        fix_markdown(src),
        "text\n\n| a   | b |\n| --- | - |\n| xxx | y |\n    | c | d |\n    | - | - |\n    | eee | f |\n"
    );
}

#[test]
fn a_table_stops_before_a_row_starting_with_an_ideographic_space() {
    // 全角の空白は字下げでなくセルの内容。取り除いて揃えると、行のセルが変わる
    let src = "| a | b |\n| - | - |\n| xxx | y |\n\u{3000}| ccc | d |\n";
    assert_eq!(
        fix_markdown(src),
        "| a   | b |\n| --- | - |\n| xxx | y |\n\u{3000}| ccc | d |\n"
    );
}
