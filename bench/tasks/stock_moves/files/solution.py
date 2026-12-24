def transfer(db, moves):
    with db:
        for source, dest, qty in moves:
            if qty < 0:
                raise ValueError("negative quantity")
            db.execute("UPDATE stock SET units = units - ? WHERE sku = ?", (qty, source))
            db.execute("UPDATE stock SET units = units + ? WHERE sku = ?", (qty, dest))
