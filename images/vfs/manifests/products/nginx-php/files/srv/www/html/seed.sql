PRAGMA foreign_keys = ON;

CREATE TABLE authors (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    name    TEXT NOT NULL,
    country TEXT
);

CREATE TABLE books (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    title     TEXT NOT NULL,
    author_id INTEGER REFERENCES authors(id),
    year      INTEGER,
    price     REAL
);

INSERT INTO authors (name, country) VALUES
    ('Ursula K. Le Guin', 'USA'),
    ('Jorge Luis Borges', 'Argentina'),
    ('Italo Calvino', 'Italy'),
    ('Octavia E. Butler', 'USA');

INSERT INTO books (title, author_id, year, price) VALUES
    ('A Wizard of Earthsea', 1, 1968, 12.99),
    ('The Left Hand of Darkness', 1, 1969, 14.50),
    ('Ficciones', 2, 1944, 11.00),
    ('Labyrinths', 2, 1962, 13.25),
    ('Invisible Cities', 3, 1972, 10.75),
    ('If on a winter''s night a traveler', 3, 1979, 15.00),
    ('Kindred', 4, 1979, 13.99),
    ('Parable of the Sower', 4, 1993, 14.99);
