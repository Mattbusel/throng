from names.case import camel_to_snake

def test_simple_camel():
    assert camel_to_snake("CamelCase") == "camel_case"

def test_acronym_is_one_word():
    assert camel_to_snake("HTTPServerError") == "http_server_error"
