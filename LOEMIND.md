# Rusty PDF Converter 1.0.0

Rusty PDF Converteriga saad luua ja lugeda PDF-faile ning eksportida neid teistesse vormingutesse. Programm töötab sinu arvutis 64-bitises Windowsis (x64) ega vaja paigaldamist.

[Windowsi installer (.msi)](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64-setup.msi) · [Kaasaskantav rakendus (.exe)](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64-portable.exe) · [ZIP-fail koos juhenditega](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64.zip)

MSI-fail paigaldab rakenduse sinu kasutajakontole ja lisab otsetee menüüsse Start. PDF-failide vaikerakendust ei muudeta. Rakenduse saad eemaldada Windowsi seadete kaudu. Eelistused säilivad.

Kaasaskantava versiooni kasutamiseks käivita EXE-fail otse või paki ZIP-fail lahti ja ava **Rusty PDF Converter.exe**. Esimesel käivitamisel on kasutajaliides inglise keeles. Eesti keelele üleminekuks vali paremas ülanurgas **Eesti**. Kokku on valikus 20 keelt.

## Failide teisendamine

1. Lohista failid või kaustad aknasse. Võid kasutada ka nuppe **Lisa failid…** ja **Lisa kaust…**.
2. Kui soovid üht PDF-i, märgi **Ühenda kõik üheks PDF-iks** ja anna failile nimi. Järjekorda saad muuta ridu lohistades või noolenuppudega.
3. Vali salvestuskaust. Vaikimisi salvestatakse iga PDF algse faili kõrvale ja ühine PDF loendi esimese faili kõrvale.
4. Vajuta **Teisenda PDF-iks**. Vali loendis rida, et avada valmis PDF või vaadata veateadet.

Eraldi failide loomisel jäetakse kaustadest leitud PDF-id vaikimisi vahele. Nende lisamiseks märgi **Kaasa kaustades olevad PDF-id**. Ühendamisel lisatakse need automaatselt. Kontrolli, et loendisse ei satuks mõni varem loodud PDF.

Algfailid jäävad alles. Kui samanimeline fail on juba olemas, lisab programm nimele numbri. Kui mõne faili teisendamine ebaõnnestub, küsib programm enne osalise PDF-i salvestamist kinnitust. Katkestamisel jäävad juba salvestatud PDF-id alles.

**Kiirklahvid** — `Ctrl+O` lisab faile, `Ctrl+Enter` käivitab või katkestab teisendamise ja `Delete` eemaldab valitud read loendist.

## PDF-i lugemine ja otsing

Vali **Loe PDF-i…** ja ava fail. Lehekülge saad vahetada noolenuppudega või sisestada leheküljenumbri ja vajutada `Enter`. Kogu lehe kuvamiseks vajuta `Ctrl+0`, lehe laiuse sobitamiseks aknaga `Ctrl+1`.

Teksti otsimiseks vajuta `Ctrl+F` ja sisesta otsingusõna. **Otsi järgmist** viib järgmisele leheküljele, kus see sõna esineb. Ainult pildina skannitud lehtedelt teksti otsida ei saa.

Kui soovid PDF-e edaspidi selles programmis avada, vali lugejas **••• > Määra vaikevalikuks…**. Vali Windowsi sätetes jaotises **Vaikerakendused** failitüübi `.pdf` jaoks **Rusty PDF Converter**.

## PDF-i eksportimine

Vali põhiaknas **Ekspordi PDF…** või avatud PDF-i lugedes **Ekspordi…**. Vali vorming ja salvestuskaust.

- **PNG ja JPG** salvestavad iga lehekülje eraldi pildina. Mitme lehekülje korral luuakse piltidele oma kaust.
- **DOCX** säilitab võimaluse korral lehe suuruse ja teksti paigutuse. Klõpsa teksti muutmiseks tekstiväljal või tabelilahtris. Eraldi pilte saab liigutada, kärpida ja asendada ning nende suurust muuta.
- **PowerPoint muudetava tekstiga** lisab iga lehe eraldi slaidile. Ka slaididel saab muuta teksti, tabelilahtreid ja pilte. Pikema teksti lisamisel kontrolli, kas see mahub ära.
- **PowerPoint piltidena** lisab iga lehekülje slaidile tervikpildina. Mõlema valiku puhul salvestatakse esitlus PPTX-failina.
- **HTML** salvestab kujunduse, valitava teksti ja pildid ühte veebifaili, mis töötab ka võrguühenduseta.
- **TXT** salvestab PDF-ist eraldatava lihtteksti.

Wordi ja PowerPointi eksport tuvastab korrapärase ruudustikuga või korduva reavarjutusega tabelid, kui lahtrite tekst on ühel real. Keerukate tabelite tekst võib jääda eraldi tekstiväljadele. Kattuvad, kärbitud või maskiga pildid võivad jääda taustapildi osaks.

Skannitud või keeruka kujundusega lehed võidakse DOCX-, PPTX- ja HTML-faili lisada tervikpildina. Programm ei tuvasta piltidelt teksti (OCR). Enne tundliku sisuga faili jagamist kontrolli tulemust. Teisendamine ei taga peidetud teabe eemaldamist.

## Millal on vaja lisatarkvara?

- **Tavalised pildid ja PDF-id** ei vaja lisaprogramme. Kaamera RAW-failide jaoks on vaja kontrollitud LibRaw teeki (`resources\images\raw_r.dll`) ja selle sõltuvusi. Kaameramudeli tugi sõltub LibRaw versioonist.
- **Wordi, Exceli ja PowerPointi failide** jaoks peab arvutis olema Microsoft Office või LibreOffice. Vanemate Office’i failide ning RTF-, XLSB-, ODS-, Visio- ja Publisheri failide jaoks on vaja LibreOffice’it.
- **Veebilehtede, teksti ja lähtekoodi** teisendamiseks on vaja brauserit Microsoft Edge, Google Chrome või Brave. Sama kehtib SVG-, Markdown-, CSV-, TSV-, EML- ja EPUB-failide kohta.

## Kui faili ei saa teisendada

Kasuta kohalikke faile ja kaustu. Kopeeri võrgukettal olevad failid esmalt kohalikule kettale. Ühe PDF-i või rasterpildi suurim lubatud maht on 512 MiB ja Office’i dokumendil 256 MiB. PDF-is võib olla kuni 10 000 lehekülge.

Programm kontrollib muu hulgas PDF-i aktiivset sisu, manuseid, Office’i makrosid ja väliseid andmeallikaid. Tavalised valemid, vormiväljad ja veebilingid on üldjuhul lubatud. Esimesel teisendamisel kontrollib programm LibreOffice’i ajutises profiilis näidisteksti abil Liberationi fonte. Kui kontrollrida on loetav, kuid mõne fondi tekst puudub, asendab programm selle fondi Windowsi fondiga. See võib muuta küljendust. Vajaduse korral küsi saatjalt makrode ja väliste sõltuvusteta koopiat. Kui usaldusväärne PDF avaneb, aga seda ei saa ühendada, võid lehed PNG-piltidena eksportida ja uuesti PDF-iks teisendada. Sellises koopias ei saa teksti otsida ning vormid ja digiallkirjad ei säili. Hoia originaal alles.

HTML- ja Markdown-failid prinditakse staatilisel kujul. Skriptide loodud sisu ja veebipildid võivad puududa. Kui Windows on märkinud faili internetist pärinevaks, ei loeta selle kõrval olevaid pilte automaatselt. Hoia Windows, brauser ja kontoritarkvara ajakohased. Kontrollid ei taga faili ohutust. Fotodele lisatud asukohaandmed võivad PDF-is säilida.

## Sätted ja litsents

Programm salvestab sätted ja viimati valitud väljundkausta asukoha käivitusfaili kõrval olevasse faili `settings.json`. Kui sinna kirjutada ei saa, loob programm kausta `%LOCALAPPDATA%\Rusty PDF Converter` iga programmikoopia jaoks eraldi alamkausta. Kui jagad kasutatud programmikausta, jäta `settings.json` sellest välja.

Programmi enda lähtekood ja ikoon on MIT-litsentsiga. Kolmandate osapoolte komponentidele kehtivad nende enda litsentsid. Käsurea valikud leiad failist `usage.txt` ning juhised programmi lähtekoodist koostamiseks failist `README.md`.
