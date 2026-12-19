from names.case import camel_to_snake

def test_hidden_snake():
    assert camel_to_snake("getHTTPResponseCode") == "get_http_response_code"
    assert camel_to_snake("simple") == "simple"
    assert camel_to_snake("parseXML") == "parse_xml"
    assert camel_to_snake("userID") == "user_id"
