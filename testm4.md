Le binaire existant date d'avant les corrections — \*\*il faut le recompiler\*\* avant de l'envoyer.



\# M1 — 2 minutes, tout seul



\*\*1.\*\* Ouvre un terminal dans `D:\\skyshare\\spike` et lance :



```bash

cargo run --release -p sky-probe -- capture --seconds 30

```



\*\*2.\*\* Pendant les 30 secondes : \*\*bouge des fenêtres, fais défiler une page web.\*\* Sans mouvement, Windows ne produit aucune image et la mesure ne vaut rien.



\*\*3.\*\* Relève ce qui s'affiche à la fin : \*\*FPS moyen\*\*, délais dépassés, pire intervalle.



✅ C'est bon si \*\*FPS moyen ≥ 59\*\*.



\---



\# M4 — 15 minutes, avec ton ami



\### Avant de le déranger



\*\*1.\*\* Recompile — obligatoire, la version actuelle est périmée :



```bash

cargo build --release -p sky-probe

```



\*\*2.\*\* Le fichier à envoyer est ici : `D:\\skyshare\\spike\\target\\release\\sky-probe.exe`



\*\*3.\*\* Envoie-lui \*\*deux fichiers\*\* sur Discord : cet `.exe` et `D:\\skyshare\\spike\\README-AMI.md`



\### Le test



\*\*4.\*\* Toi, tu lances :



```bash

cargo run --release -p sky-probe -- host --source synthetique --seconds 5

```



⚠️ \*\*Ne retire pas `--source synthetique`.\*\* Sans ça tu enverrais ton écran réel chez lui, et son programme l'écrirait sur son disque.



\*\*5.\*\* Ton terminal affiche un gros bloc de texte commençant par `SKY1:`. \*\*Copie-le entièrement\*\* et envoie-lui sur Discord.



\*\*6.\*\* Lui, dans son terminal, lance :



```bash

.\\sky-probe.exe view --seconds 10

```



\*\*7.\*\* Il colle ton bloc `SKY1:` → son terminal affiche \*\*son propre bloc\*\* `SKY1:` en retour.



\*\*8.\*\* Il te le renvoie. \*\*Tu le colles dans ton terminal.\*\* Tu as 10 minutes, avec un rappel toutes les 30 secondes.



\*\*9.\*\* En quelques secondes, les deux écrans affichent `CONNECTÉ` ou `ÉCHEC`.



\### Ce qu'il faut relever



\*\*Une capture d'écran entière des deux côtés\*\* — pas un résumé. C'est le texte exact qui porte l'information.



Plus : son opérateur Internet et le tien, et si vous êtes en fibre ou en 4G.



✅ C'est bon si \*\*CONNECTÉ en moins de 8 secondes\*\* après ton collage.



❌ Si c'est `ÉCHEC` : \*\*ne conclus rien toi-même\*\*, envoie-moi les deux captures. Le message distingue trois situations très différentes, et deux d'entre elles ne veulent pas dire que le pair-à-pair ne marche pas.



⚠️ \*\*N'active jamais le journal détaillé\*\* en cas d'échec — vos deux adresses IP sortiraient en clair dans la console, donc dans la capture que tu partagerais.

