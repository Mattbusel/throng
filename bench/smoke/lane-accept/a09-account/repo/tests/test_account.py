import pytest
from bank.account import Account

def test_deposit():
    a = Account()
    a.deposit(10)
    assert a.balance == 10

def test_no_overdraft():
    a = Account(5)
    with pytest.raises(ValueError):
        a.withdraw(6)
    assert a.balance == 5
