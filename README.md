![Postfire Cluster — Firebird → PostgreSQL — Asynchronous Replication](assets/postfire.png)

# Postfire Cluster

[Magyar](#magyar) · [English](#english)

## Magyar

Egy régi rendszer modernizálásakor az egyik legijesztőbb kérdés, hogy mennyi időre kell leállni az adatbázisváltás miatt. Napok vagy akár hetek kiesését kevés rendszer engedheti meg magának.

– Mi lenne, ha egy klaszterbe kötnénk a Firebirdöt és a PostgreSQL-t?<br>
– De hát az két különböző adatbázis! Ez lehetetlen!<br>
– **Fogd meg a söröm!** 🍺

Átálláskor a Firebird replika helyét a PostgreSQL veszi át. Az alkalmazás továbbra is a Firebirdbe ír, a Postfire pedig aszinkron módon továbbítja a változásokat.

![A Firebird naplófogadása leállt. A Postfire az elsődleges Firebird változásait a PostgreSQL-be továbbítja.](assets/overview.svg)

### Telepítés és konfiguráció

A mellékelt `bin/postfire` Linux x86-64 rendszeren készült. A futtatáshoz kompatibilis glibc, libfbclient és libpq szükséges. A közös parancslista a lap alján található. Más rendszeren fordítsd újra Rust, Cargo és a két klienskönyvtár fejlesztői csomagjaival.

**A használathoz elég a bináris és egy konfigurációs fájl.** Rust és Cargo csak a fordításhoz kell. Másold a `bin/postfire` programot és a `config/postfire.conf.example` mintát egy privát könyvtárba. A másolatot nevezd át `postfire.conf` névre, és csak ebben add meg a valódi adatokat. A program futáskor olvassa a fájlt. A minta a fordításhoz sem szükséges.

A következő példa már inicializált PostgreSQL-célhoz használható, ha a két fájl ugyanabban a könyvtárban van. A parancsokat ebből a könyvtárból futtasd.

```sh
chmod 700 postfire
chmod 600 postfire.conf
./postfire postfire.conf follow
```

A `follow` minden feldolgozási kör után újraolvassa a fájlt. A beérkező és az archív könyvtár módosítása a következő körben lép életbe. A `POSTFIRE_PG` változásakor a program újracsatlakozik. A fájlt ideiglenes másolatból, egyetlen átnevezéssel cseréld le. Olvasási, érvényesítési vagy kapcsolódási hiba esetén a program leáll. Javítás után indítsd újra. A `FIRST_SEGMENT` csak az `init` parancsra hat.

Az útmutató további példáiban a `bin/postfire` helyett használd a `./postfire` parancsot, ha a két fájl egy könyvtárban van. A parancsokban a `CONFIG` helyére a megfelelő privát fájl elérési útját írd. Soronként egy UTF-8 kódolású `kulcs=érték` párt adj meg. A program az első egyenlőségjelnél bontja a sort, levágja a külső szóközöket, és a `#` jellel kezdődő sorokat kihagyja. Nincs változóhelyettesítés. A teljes értéket ne tedd idézőjelbe.

### Átállás

#### 1. A Firebird replika konfigurálása

![A forrás és a replika ugyanazt a naplóátadó könyvtárat használja](assets/step-1.svg)

Ha már működik a replika, ellenőrizd a beállításokat, és folytasd a 2. lépés ellenőrzésével. Meglévő adatbázist ne írj felül. Új telepítésnél készíts mentést, majd az elsődleges adatbázison engedélyezd az összes tábla publikálását. Ellenőrizd, hogy minden replikált táblának van elsődleges kulcsa.

```sql
ALTER DATABASE INCLUDE ALL TO PUBLICATION;
ALTER DATABASE ENABLE PUBLICATION;
COMMIT;
```

A példában két külön [Firebird 5](https://github.com/FirebirdSQL/firebird/blob/v5.0-release/doc/README.replication.md) példány és közös átadókönyvtár szerepel. A helyőrzőket cseréld a helyi útvonalakra, a csúcsos zárójeleket is eltávolítva. Az elsődleges szerver `replication.conf` fájljában a munkakönyvtár és az átadókönyvtár különüljön el.

```ini
database = <PRIMARY_DB>
{
    journal_directory = <JOURNAL>
    journal_archive_directory = <INBOX>
    journal_archive_timeout = 2
}
```

A fogadó szerver `replication.conf` fájljában a saját adatbázisára és az átadókönyvtár ott látható útvonalára hivatkozz.

```ini
database = <REPLICA_DB>
{
    journal_source_directory = <INBOX>
    apply_idle_timeout = 2
}
```

Az INBOX tartalmát később a Postfire olvassa a `POSTFIRE_INBOX` útvonalon. A `POSTFIRE_ARCHIVE` ettől különálló könyvtár. Egyszerre csak az egyik fogadó dolgozhatja fel a naplót.

#### 2. A Firebird replika indítása

![A Firebird replika feldolgozza az elsődleges adatbázis lezárt naplóit](assets/step-2.svg)

Új replika indításához készíts [online fizikai mentést az nbackup eszközzel](https://firebirdsql.org/file/documentation/html/en/firebirddocs/nbackup/firebird-nbackup.html) a működő elsődleges szerveren. A naplókat a mentés kezdetétől őrizd meg. A nagybetűs helyőrzőket helyettesítsd a megfelelő fájlútvonalakkal.

```sh
nbackup -BACKUP 0 "PRIMARY_DB" "BACKUP_FILE"
```

Vidd át a mentést a fogadó gépre. Új adatbázisfájlba állítsd vissza a replikációs sorszám megőrzésével, majd a másolatot állítsd replika módba.

```sh
nbackup -SEQUENCE -RESTORE "REPLICA_DB" "BACKUP_FILE"
gfix -replica read_only "REPLICA_DB"
```

Indítsd el vagy indítsd újra a fogadó Firebird példányt. A naplókban ellenőrizd a szegmensek hibamentes alkalmazását és a replika felzárkózását.

**Átállási ellenőrzés.** A `check-replica` a két adatbázis tábláit hasonlítja össze. Folyamatos írás közben a két lekérdezés eltérő időpontot láthat, ezért az eredmény önmagában nem igazolja a naplóhatárt.

```sh
bin/postfire CONFIG check-replica
```

#### 3. Az átadás leállítása és a függő tranzakciók befejezése

![A fogadó leáll, a forrás naplózása folytatódik](assets/step-3.svg)

1. **Állítsd le az új szegmensek átadását a replikának.** A master továbbra is ír és archivál. Közös könyvtár esetén az új szegmenseket külön gyűjtsd, hogy a fogadó ne olvassa be őket. Jegyezd fel az utolsó átadott szegmens sorszámát.
2. **Hagyd futni a fogadót, amíg minden átadott változást feldolgoz.** Ellenőrizd, hogy a replika az utolsó átadott szegmensig hibamentesen eljutott, és nincs függő replikált tranzakció. A [Firebird replikációs állapota](https://github.com/FirebirdSQL/firebird/blob/v5.0-release/doc/README.replication.md) az utolsó feldolgozott szegmenst (LSS) és a nyitott tranzakciókat is nyilvántartja. A feldolgozás végén a Firebird maga törli a már szükségtelen szegmenseket. Ne töröld őket kézzel.
3. **Ha egy tranzakció lezárása későbbi szegmensben van, a várakozás önmagában kevés.** Add át sorrendben a következő szegmenseket, majd ismételd meg az ellenőrzést az új határnál. A Postfire még ne fusson.
4. **Csak ezután állítsd le a fogadót.** Kapcsold ki a fogadó `replication.conf` fájljában az adott adatbázis `journal_source_directory` beállítását, majd indítsd újra csak a fogadó példányt. Ellenőrizd, hogy a másolat lekérdezhető, de több naplót nem alkalmaz. Az elsődleges Firebird publikálása és archiválása maradjon aktív.

**Naplóhatár.** N a másolatba teljesen beépült utolsó szegmens sorszáma. Csak akkor állítsd a `FIRST_SEGMENT` értékét N+1-re, ha nincs a határon átnyúló, részben feldolgozott tranzakció. A program ezt nem ellenőrzi automatikusan. Ha a határ nem igazolható, ne kezdd meg a külső migrációt. Az élő master aktuális sorszáma erre nem használható.

#### 4. Külső migráció PostgreSQL-be

![A külső migrációs eszköz a már nem frissülő Firebird-másolatból dolgozik.](assets/step-4.svg)

**A kezdeti migrációt külön eszközzel végezd.** A rögzített Firebird-másolatból vidd át a táblákat, az adatokat és az adatbázis-objektumokat. A tárolt eljárások, függvények, triggerek és nézetek átírása és működésük ellenőrzése a külső migráció része. A Firebird master közben végig fogadja az írásokat. Őrizd meg az N utáni összes szegmenst.

A PostgreSQL `public` sémájában minden forrástáblához legyen megfelelő tábla azonos oszlopokkal, kompatibilis típusokkal, egyező NULL-szabályokkal és elsődleges kulccsal. A Postfire a csupa nagybetűs Firebird-neveket kisbetűre alakítja. A `postfire` séma maradjon szabadon.

#### 5. A Postfire replikáció indítása

![A Postfire a lezárt szegmenseket PostgreSQL-be játssza vissza](assets/step-5.svg)

Állítsd a `POSTFIRE_FB_DSN` értékét a rögzített másolatra, a `POSTFIRE_PG` értékét a migrált célra, a `FIRST_SEGMENT` értékét N+1-re. A `POSTFIRE_INBOX` a félretett és a később érkező szegmenseket fogadja.

A külön kérhető `bin/postfire CONFIG verify` az összes táblasort összehasonlítja, ezért nagy adatbázisnál idő- és memóriaigényes lehet. Az eljárások és triggerek működését nem ellenőrzi. Eltérés esetén vizsgáld ki az okot az indítás előtt.

Az `init` ellenőrzi a céltáblák szerkezetét, majd csak a `postfire` sémában hoz létre nyilvántartást a forrás azonosítójával, a mezők megfeleltetésével és a kezdőpozícióval. Üzleti adatot nem másol. Csak egyszer futtasd. Újraindításkor a `follow` a mentett pozíciótól folytatja a napló feldolgozását.

```sh
bin/postfire CONFIG init && bin/postfire CONFIG follow
```

Figyeld a `Replayed segment` üzeneteket, a feldolgozásra váró szegmensek számát és az új változásokat PostgreSQL-ben. A Firebird fogadó maradjon kikapcsolva. Az `once` egyszeri feldolgozásra használható, ha a `follow` nem fut.

A beérkező könyvtárba csak kész, atomikusan átadott `*.journal-<sorszám>` fájlok kerüljenek egyetlen forrásból. Indítás előtt hozd létre a `POSTFIRE_INBOX` és a `POSTFIRE_ARCHIVE` írható könyvtárakat. Egyik sem lehet a másik alkönyvtára. Hiány vagy hiba esetén őrizd meg a naplókat, pótold a hibás szegmenst az eredeti archívumból, majd folytasd a mentett pozícióról.

A célon táblalétrehozási, sémamódosítási és `session_replication_role` beállítási jog kell. Visszajátszáskor a normál triggerek és idegenkulcs-ellenőrzések kimaradhatnak. Használj elsődleges kulcsokat. Az összetett sémaobjektumokat és a támogatott DDL-műveleteket próbáld ki külön tesztadatbázison az átállás előtt.

## English

One of the scariest questions when modernizing a legacy system is how long it has to go offline to switch databases. Few systems can afford days or even weeks of downtime.

“What if we put Firebird and PostgreSQL in the same cluster?”<br>
“But those are two different database engines! That’s impossible!”<br>
“**Hold my beer!**” 🍺

Enter Postfire. At cutover, PostgreSQL takes over from the Firebird replica. The application keeps writing to Firebird while Postfire asynchronously replays changes into PostgreSQL.

![Firebird replay is disabled. Postfire forwards changes from the Firebird primary to PostgreSQL.](assets/overview.svg)

### Installation and configuration

The included `bin/postfire` targets x86-64 Linux and requires compatible glibc, libfbclient and libpq libraries. See the shared commands below. To rebuild, install Rust, Cargo and development packages for both client libraries.

**You only need the executable and one configuration file.** Rust and Cargo are build tools. Copy `bin/postfire` and `config/postfire.conf.example` to a private directory. Rename the copied template to `postfire.conf` and enter real settings only in that copy. Postfire reads the file at runtime. Building from source also works without the template.

For an initialized PostgreSQL target, run these commands from the directory containing both files.

```sh
chmod 700 postfire
chmod 600 postfire.conf
./postfire postfire.conf follow
```

`follow` rereads the file after each processing pass. Inbox and archive changes take effect on the next pass. Changing `POSTFIRE_PG` triggers a reconnect. Edit a temporary copy and replace the file with a single atomic rename. If reading, validation or connection fails, the process exits. Correct the settings and restart it. `FIRST_SEGMENT` only applies to `init`.

When using this two-file layout, replace `bin/postfire` with `./postfire` in the remaining examples. Replace `CONFIG` with the path to your private file. Use one UTF-8 `key=value` pair per line. The parser splits at the first equals sign, trims surrounding whitespace and ignores lines starting with `#`. It does not expand variables. Leave the entire value unquoted.

### Cutover

#### 1. Configure the Firebird replica

![Primary and replica share a journal inbox](assets/step-1.svg)

If replication is already running, review the settings and proceed to the cutover check in step 2. Never overwrite an existing database. For a new installation, take a backup and enable publication on the primary. Ensure each replicated table has a primary key.

```sql
ALTER DATABASE INCLUDE ALL TO PUBLICATION;
ALTER DATABASE ENABLE PUBLICATION;
COMMIT;
```

This example uses two separate [Firebird 5](https://github.com/FirebirdSQL/firebird/blob/v5.0-release/doc/README.replication.md) instances and a shared inbox. Replace each placeholder, including the angle brackets, with a local path. In the primary server's `replication.conf`, keep the working journal directory separate from the inbox.

```ini
database = <PRIMARY_DB>
{
    journal_directory = <JOURNAL>
    journal_archive_directory = <INBOX>
    journal_archive_timeout = 2
}
```

On the receiving server, set `replication.conf` to reference the replica database and the same inbox as mounted on that server.

```ini
database = <REPLICA_DB>
{
    journal_source_directory = <INBOX>
    apply_idle_timeout = 2
}
```

Postfire will later read that inbox through `POSTFIRE_INBOX`. Use a separate directory for `POSTFIRE_ARCHIVE`. Never run both receivers at once.

#### 2. Start the Firebird replica

![The Firebird receiver applies sealed journal segments](assets/step-2.svg)

For a new replica, take an [physical backup with nbackup](https://firebirdsql.org/file/documentation/html/en/firebirddocs/nbackup/firebird-nbackup.html) on the running primary. Retain the journals from the start of the backup. Replace uppercase file placeholders with local paths.

```sh
nbackup -BACKUP 0 "PRIMARY_DB" "BACKUP_FILE"
```

Transfer the backup to the receiving host. Restore to a new file, preserving the replication sequence, then enable replica mode on the copy.

```sh
nbackup -SEQUENCE -RESTORE "REPLICA_DB" "BACKUP_FILE"
gfix -replica read_only "REPLICA_DB"
```

Start or restart the receiving Firebird instance. Check its logs for successful replay and let it catch up.

**Cutover check.** `check-replica` compares tables. With concurrent writes, the two reads can see different points in time. A comparison alone cannot establish the replay boundary.

```sh
bin/postfire CONFIG check-replica
```

#### 3. Stop delivery and drain the replica

![Firebird replay stops while the primary keeps journaling](assets/step-3.svg)

1. **Stop delivering new segments to the replica.** Keep the primary online and archiving. If the inbox is shared, stage new segments separately so the receiver cannot consume them. Record the last delivered sequence number.
2. **Keep the receiver running until it finishes replay.** Confirm it reached the last delivered segment without errors and has no pending replicated transactions. [Firebird replication state](https://github.com/FirebirdSQL/firebird/blob/v5.0-release/doc/README.replication.md) tracks the last processed segment (LSS) and active transactions. Firebird deletes segments it no longer needs after successful replay. Never remove them manually.
3. **Waiting alone cannot finish a transaction whose commit or rollback is in a later segment.** Deliver further segments in order and repeat the checks at the new boundary. Keep Postfire stopped.
4. **Only then disable the receiver.** Disable `journal_source_directory` for this database in the receiver’s `replication.conf` and restart only the receiving instance. Confirm the copy remains accessible for queries and applies no more segments. Keep publication and archiving enabled on the primary.

**Replay boundary.** Let N be the last segment fully reflected in the copy. Set `FIRST_SEGMENT` to N+1 only if no partially replayed transaction spans the boundary. Postfire does not check this automatically. If you cannot establish a safe boundary, stop before external migration. Do not infer it from the live primary’s current sequence.

#### 4. External migration to PostgreSQL

![An external migration tool reads the frozen Firebird copy.](assets/step-4.svg)

**Use a separate tool for the initial migration.** Transfer the tables, data and database objects from the frozen Firebird copy. Converting stored procedures, functions, triggers and views and testing their behavior are part of that external migration. The Firebird primary keeps accepting writes. Retain every segment after N.

Each source table needs a matching table in the PostgreSQL `public` schema with matching columns, compatible types, the same nullability and a matching primary key. Postfire converts all-uppercase Firebird identifiers to lowercase. Reserve the `postfire` schema for initialization.

#### 5. Start Postfire replication

![Postfire replays sealed journal segments into PostgreSQL](assets/step-5.svg)

Set `POSTFIRE_FB_DSN` to the frozen copy, `POSTFIRE_PG` to the migrated target and `FIRST_SEGMENT` to N+1. Deliver the retained and future segments to `POSTFIRE_INBOX`.

The optional `bin/postfire CONFIG verify` compares all table rows and can take considerable time and memory. It does not test procedures or triggers. Investigate any differences before starting replay.

Run `init` once. It checks target table structure and records the source identity, field mappings and starting position in the `postfire` schema without copying business data. On restart, run only `follow` to resume from the saved position.

```sh
bin/postfire CONFIG init && bin/postfire CONFIG follow
```

Monitor `Replayed segment` messages, the backlog and new changes in PostgreSQL. Keep Firebird replay disabled. Use `once` for a single pass while `follow` is stopped.

Deliver only complete `*.journal-<number>` files from one source to the inbox using atomic placement. Before starting replay, create writable `POSTFIRE_INBOX` and `POSTFIRE_ARCHIVE` directories. Neither may be inside the other. If a segment is missing or damaged, preserve the journals, restore the segment from the original archive and resume from the stored position.

The target requires permission to create tables, alter schemas and set `session_replication_role`. Replay can bypass ordinary triggers and foreign key checks. Use primary keys. Test complex schema objects and DDL support in a separate database before cutover.

## Beállítások / Settings

| Kulcs / Key | Magyar | English |
|---|---|---|
| POSTFIRE_FB_DSN | Master az összehasonlításhoz, rögzített másolat az `init` és `verify` parancshoz | Primary for comparison, frozen copy for `init` and `verify` |
| POSTFIRE_REPLICA_DSN | Csak a replika ellenőrzéséhez | Replica DSN for check-replica only |
| POSTFIRE_FB_USER | Firebird felhasználó | Firebird account |
| POSTFIRE_FB_PASSWORD | Firebird jelszó | Firebird password |
| POSTFIRE_PG | Teljes libpq kapcsolati karakterlánc | Complete libpq connection string |
| POSTFIRE_INBOX | Lezárt naplók könyvtára | Sealed journal directory |
| POSTFIRE_ARCHIVE | Feldolgozott naplók könyvtára | Processed journal directory |
| FIRST_SEGMENT | Első feldolgozandó sorszám, csak az `init` parancshoz | First sequence to replay, init only |

## Parancsok / Commands

Fordítás forrásból / Build from source

```sh
cargo build --release --locked
```

A fordítás eredménye a `target/release/postfire`. Saját fordítás esetén a fenti parancsokban ezt használd a mellékelt `bin/postfire` helyett.

The build produces `target/release/postfire`. To run your own build, substitute that path for the bundled `bin/postfire` in the commands above.

Egyszeri feldolgozás a folyamatos mód helyett / Single pass instead of continuous replay

```sh
bin/postfire CONFIG once
```
