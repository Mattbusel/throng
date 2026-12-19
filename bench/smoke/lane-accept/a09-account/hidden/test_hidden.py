import pytest
from bank.account import Account

def test_hidden_withdraw():
    a = Account(5)
    a.withdraw(5)
    assert a.balance == 0
    with pytest.raises(ValueError):
        Account(5).withdraw(-1)
    with pytest.raises(ValueError):
        Account(5).withdraw(0)
