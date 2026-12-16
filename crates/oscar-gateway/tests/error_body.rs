//! What a platform answered with an error is said on one line: a proxy's
//! HTML page by its title, anything else with its line breaks folded and
//! cut to a length.

use oscar_gateway::error_body;

#[test]
fn an_html_error_page_is_told_by_its_title() {
    let page = "<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body>\r\n\
                <center><h1>502 Bad Gateway</h1></center>\r\n<hr><center>nginx</center>\r\n\
                </body>\r\n</html>\r\n";
    assert_eq!(error_body(page, 300), "502 Bad Gateway");
    let upper = "<!DOCTYPE HTML>\n<HTML><HEAD><TITLE>\n  503 Service\n  Unavailable\n</TITLE>";
    assert_eq!(error_body(upper, 300), "503 Service Unavailable");
}

#[test]
fn a_page_without_a_title_is_told_by_its_heading_or_its_text() {
    let heading = "<html><body><h1 class=\"e\">Gateway Timeout</h1><p>later</p></body></html>";
    assert_eq!(error_body(heading, 300), "Gateway Timeout");
    let bare = "<html><body><p>The server is\n<b>down</b> for maintenance.</p></body></html>";
    assert_eq!(error_body(bare, 300), "The server is down for maintenance.");
}

#[test]
fn anything_else_is_one_line_and_cut_to_its_length() {
    let json = "{\"errcode\": \"M_FORBIDDEN\",\n  \"error\": \"You are not invited\"}";
    assert_eq!(
        error_body(json, 300),
        "{\"errcode\": \"M_FORBIDDEN\", \"error\": \"You are not invited\"}"
    );
    // Text that merely mentions a tag is not a page.
    assert_eq!(error_body("bad <title> here", 300), "bad <title> here");
    let long = "é".repeat(500);
    let cut = error_body(&long, 300);
    assert_eq!(cut.chars().count(), 300);
    assert!(cut.ends_with('…'), "{cut}");
    assert_eq!(error_body("", 300), "");
}
