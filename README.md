# sixhz

<img src="assets/sixhz.png" width="96" alt="Logo do sixhz: uma onda e as suas seis amostras">

Player de música em alta resolução para Windows e Android, leve e escrito em Rust. Toca os arquivos que você tem no computador e no celular.

## O que faz

- Toca FLAC, ALAC, WAV, AIFF, MP3, AAC, Ogg Vorbis e DSD (DSF, DFF e ISO de SACD). Álbuns em um arquivo só, com CUE, aparecem com as faixas separadas.
- DSD convertido para PCM ou, com o volume em 100% e sem nenhum ajuste de som, sem mudança por DoP. Não dá para mudar o volume de um DSD puro, então em qualquer outro caso ele vira PCM.
- Mais de 2 canais: inteiros no DAC que os tem, ou misturados em 2.
- Botões de anterior, tocar/pausar e próxima na miniatura da barra de tarefas.
- Músicas do seu servidor (Subsonic, Navidrome, Jellyfin, WebDAV e pastas de rede) junto com as do computador e do celular.
- Modo exclusivo (WASAPI): o áudio vai direto ao DAC, na resolução original de cada faixa.
- ASIO no PC: o áudio vai pelo driver do DAC, sem passar pelo Windows. Cada driver tem um volume só dele, que começa baixo.
- Taxa de saída: se o dispositivo não aceita a taxa de uma faixa no modo exclusivo, o sixhz converte com alta qualidade para a melhor que ele aceita. Também dá para escolher sempre uma taxa.
- Passa de uma faixa para outra sem pausa, quando as duas têm o mesmo formato. Se quiser, uma entra suave sobre a outra (crossfade).
- Upsampling, se quiser: cada música sobe para o dobro da taxa, ou mais, até onde o DAC aceitar.
- Filtros de reamostragem (fase linear, fase mínima ou corte suave) e dither à escolha (TPDF, TPDF agudo, noise shaping ou nenhum).
- Compensação de loudness: mais graves e agudos conforme o volume baixa.
- Um equalizador para cada saída, que troca sozinho com o fone, a caixa ou o DAC.
- No PC, atraso e polaridade de cada caixa, e corte para subwoofer em dispositivos com saída para ele.
- Espectrograma, detector de falso hi-res e conferência de CDs ripados no AccurateRip.
- Correção de sala por convolução, com um arquivo de impulso (WAV) feito no REW, no rePhase e em outros.
- Mostra o caminho real do som e só diz "bit-perfect" quando nada é alterado.
- Medidor de nível (pico e RMS) nos detalhes da qualidade e, se quiser, ao lado do volume.
- Biblioteca por álbum, artista e faixa, com busca que ignora acentos. Cada nome numa faixa com convidados tem sua própria página, com as participações.
- Mostra a faixa dinâmica (DR) dos álbuns e os detalhes técnicos de cada arquivo.
- Fila, ordem aleatória, repetição, favoritas, playlists e histórico. Ao abrir, a fila volta pausada no ponto em que parou.
- Retrospectiva: minutos ouvidos, músicas, artistas e álbuns mais tocados e as horas em que você mais ouve, por mês, por ano ou desde o começo.
- A retrospectiva também vira uma imagem do tamanho dos stories.
- Playlists que se montam sozinhas e, no PC, com uma regra sua: palavras, notas, vezes ouvidas, datas e qualidade.
- Mesma vibe: escolha uma música e veja as que soam parecido na sua biblioteca. A análise do som é feita no seu computador, uma vez por música.
- Continua sozinho: no fim do álbum ou da pasta vem o próximo, ou músicas na vibe da última que você escolheu. Dá para desligar em Ajustes.
- Letra sincronizada: a linha cantada fica em destaque e um clique leva até ela.
- Timer para dormir: para a música depois de um tempo ou no fim da música ou do álbum.
- Mini player sempre à frente das outras janelas, compacto ou com a capa grande (Ctrl+Shift+M).
- Equalizador de 10 faixas, com predefinições, e balanço entre esquerda e direita. Desligado e no centro, o som não é alterado.
- Equalizador paramétrico: importe o ParametricEQ.txt do AutoEQ para o seu fone e ajuste cada filtro.
- Slowed + reverb: qualquer música mais lenta ou mais rápida, com reverb, e uma cópia assim pelo conversor.
- Som pela sensação: mais grave, mais corpo, voz mais na frente, menos chiado e mais ar, sem mexer em frequências.
- Crossfeed para fones: mistura um pouco de cada lado no outro, como em caixas de som.
- Volume igual entre faixas (ReplayGain), por faixa, por álbum ou automático. Sem etiquetas, o volume de cada música é medido no seu computador, uma vez.
- Oito temas de cores, em Ajustes.
- Teclas de mídia do teclado e painel de mídia do Windows.
- Atalhos globais à sua escolha, que valem dentro de um jogo. Vêm desligados.
- Modo jogo: a música abaixa quando alguém fala no Discord. O sixhz só vê o nível do som dele, não ouve nem grava nada. Vem desligado.
- Controle pelo celular: qualquer navegador no mesmo Wi-Fi troca a música, sem instalar nada, e pode também tocá-la no próprio aparelho.
- Toca em aparelhos Chromecast, DLNA e AirPlay pela rede, a partir do PC e do celular.
- Qobuz e Tidal, com a sua conta.
- Biografia do artista, créditos e resenhas na tela do álbum e do artista. Vem desligado.
- Conversor para MP3, FLAC e WAV, que mantém as informações e a capa.
- Abre músicas pelo Explorador de Arquivos ou arrastadas para a janela.
- Desfazer, reordenar a fila e as playlists arrastando, ordenar listas por coluna e atalhos de teclado (F1 mostra todos).
- Cópia diária das playlists e favoritas, e músicas que mudam de pasta ou de nome continuam nelas.
- Notas de 1 a 5 estrelas, e volume máximo para cada saída.
- Modo básico, só com o essencial e mais leve, ou avançado, com tudo. Trocar de modo não apaga nenhum ajuste.
- Organiza músicas novas em pastas de artista e álbum, com revisão antes, repetidas na Lixeira e Desfazer.
- Last.fm: registra o que você ouve, com uma chave sua. Vem desligado.
- Fila compartilhada: amigos no mesmo Wi-Fi adicionam músicas à fila pelo navegador do celular deles, e só isso.
- Card para compartilhar: uma imagem com a capa e o nome da música, no tamanho dos stories.
- Discord: mostra no perfil “Ouvindo sixhz” com música, artista, capa e tempo restante. É só ligar, sem cadastro. Vem desligado.

O que mudou em cada versão está em [CHANGELOG.md](CHANGELOG.md).

## Controle pelo celular

Em Ajustes, marque "Controlar o sixhz pelo celular" e aponte a câmera do celular para o código. O celular precisa estar no mesmo Wi-Fi. Na primeira vez, o Windows pergunta se o sixhz pode usar a rede: permita em redes privadas.

- Sem câmera, abra o endereço mostrado (por exemplo http://192.168.0.10:6600) e digite o código de 6 dígitos que aparece ao lado do QR.
- Vem desligado. Ligado, só aceita aparelhos da rede local que leram o QR ou digitaram o código. Depois de 5 códigos errados, cada nova tentativa espera mais, de 30 segundos até 10 minutos.
- "Trocar código" troca o QR e o código de 6 dígitos e desconecta todos os aparelhos que já tinham entrado.
- "Ouvir neste aparelho", na página, faz a música tocar no celular em vez do PC, como numa caixa, seguindo a fila. O que o navegador não toca (por exemplo hi-res acima de 48 kHz) vai convertido para WAV de 16 bits. Desligar, ou fechar a página, devolve a música ao PC.
- A página não usa nada da internet: tudo vem do sixhz, no seu computador.

## Android

O sixhz para Android (Android 8 ou mais novo, processador de 64 bits ARM) toca as músicas das pastas Música e Download do celular e, pelo Wi-Fi, as da biblioteca do PC.

- No PC, ligue "Controlar o sixhz pelo celular" em Ajustes. No celular, abra "No PC", toque em "Procurar PCs na rede" ou digite o endereço mostrado no PC, e digite o mesmo código de 6 dígitos. O PC manda cada arquivo como está, e o celular o decodifica.
- Em "Saída", escolha onde tocar: alto-falante, fone com fio, Bluetooth, USB ou o PC, que continua a fila do ponto em que ela estava.
- Controle o que toca no PC: capa, volume, favorita e a fila dele. Para ver a fila e passar a música para o PC, o sixhz do PC precisa ser o 0.8.0 ou mais novo.
- DAC USB direto: toca em DACs USB Audio Class 1 e 2 sem passar pelo mixer do Android, na taxa e nos bits do arquivo, em PCM, DoP ou DSD nativo. O volume é o do sixhz e começa baixo em cada DAC novo. Se o DAC não tiver a taxa do arquivo, o sixhz converte. É novo e foi testado até agora com um DAC simulado.
- Nas outras saídas, o mixer do Android pode reamostrar o som. O caminho do som, no player, mostra isso.
- Playlists, favoritas, notas, contagem de plays e tempo ouvido ficam iguais no celular e no PC, enquanto os dois estão abertos e conectados. O equalizador e os perfis de som também, se você ligar.
- "Baixar para o celular", num álbum, numa playlist ou numa música do PC, guarda uma cópia que toca sem Wi-Fi. As cópias ficam na pasta do sixhz e saem junto se o app for desinstalado.
- "Baixar tudo para o celular", na aba No PC, leva a biblioteca inteira pelo Wi-Fi, depois de mostrar o tamanho e o espaço livre.
- Widget para a tela inicial e Android Auto, com as músicas que estão no celular. Como o sixhz não vem da Play Store, o Android Auto só o mostra com "Fontes desconhecidas" ligado nos ajustes de desenvolvedor dele.
- A biblioteca pode ser vista por pastas, e a música continua depois de fechar o app nos recentes.
- Com fone Bluetooth, o caminho do som mostra o codec, nos celulares que o dizem aos apps.
- "Som" tem o equalizador gráfico e o paramétrico, perfis do AutoEQ, balanço, crossfeed e volume igual. A taxa de saída pode ser automática, igual à do Android ou fixa.
- Com a tela desligada a música continua, com os controles na notificação e na tela de bloqueio. Uma ligação ou outro app pausa a música, e tirar o fone também.
- Para gerar o APK, sem Gradle: `android\build.ps1`. Precisa do JDK, do SDK e do NDK em `%USERPROFILE%\android-tools`, e da chave `sixhz.keystore`, a mesma em todas as versões. Gera `dist\sixhz-<versão>-android-arm64.apk`.

## Aparelhos na rede

Em Ajustes, em "Saída de áudio", o grupo "Aparelhos na rede" lista os Google Home, Nest, Chromecast e grupos de caixas, os aparelhos DLNA e os AirPlay da sua rede. No celular, eles ficam em "Saída". Escolha um e a música continua nele, do mesmo ponto; escolha uma saída do PC ou do celular para trazer de volta. Os dois precisam estar na mesma rede.

- AirPlay é o da primeira geração (AirPort Express, muitos receivers e caixas, shairport-sync). HomePod, Apple TV e aparelhos com senha ainda não tocam. Ele começa com o volume em 30%.
- Foi testado até agora com uma caixa Google Cast e com aparelhos DLNA e AirPlay simulados.
- A caixa busca as músicas no sixhz, por um endereço que só vale para as últimas faixas. Na primeira vez, o Windows pode perguntar se o sixhz pode usar a rede: permita em redes privadas, ou a caixa não consegue buscar o som.
- FLAC e WAV até 24 bits / 96 kHz, MP3, AAC e Ogg vão como estão. ALAC, AIFF e arquivos acima de 96 kHz são convertidos antes para WAV de até 96 kHz.
- Na caixa, o equalizador, o balanço e o bit-perfect não valem, e o volume é o dela. Entre uma faixa e outra há uma pequena pausa.
- Se a conexão cair, a música pausa e o sixhz avisa.

## Qobuz e Tidal

No modo avançado, a página **Streaming** (no celular, "Qobuz e Tidal" nos Ajustes) entra com a sua conta. Os dois serviços só falam com aplicativos registrados, e o sixhz não traz nenhum, porque os termos deles proíbem compartilhar essas chaves. Você registra um em seu nome e cola os dados no app.

- **Qobuz**: precisa de um `app_id` e um `app_secret`, pedidos por e-mail a api@qobuz.com. Com eles e uma assinatura, mostra as favoritas, busca no catálogo e toca no sixhz. A senha é digitada só no app e não é guardada.
- **Tidal**: precisa do Client ID de um aplicativo criado em developer.tidal.com, com as permissões `user.read` e `collection.read` e o endereço de retorno `http://localhost:8765/`. O login é na página do próprio Tidal. Os termos dele não deixam outros apps tocarem as faixas inteiras, então o sixhz mostra as favoritas e abre cada uma no Tidal.
- A sessão fica no Gerenciador de Credenciais do Windows ou, no celular, fechada com uma chave do Android.
- Foi testado até agora só com servidores simulados, sem uma conta de verdade.

This application uses the Qobuz API but is not certified by Qobuz.

## ASIO

No modo avançado do PC, os drivers ASIO instalados aparecem em Ajustes, em "Saída de áudio". O sixhz só carrega um driver quando você o escolhe e toca algo.

- O volume do Windows não vale no ASIO. Cada driver tem o volume dele no sixhz, que começa em 20%, e o volume máximo por saída vale também.
- Usa as duas primeiras saídas do driver, ou mais quando a música tem mais canais. PCM, DoP e DSD nativo, conforme o driver.
- Foi testado até agora com um driver simulado.

ASIO é uma marca e um software da Steinberg Media Technologies GmbH.

## Compilar

Precisa do Rust e das ferramentas de C++ do Visual Studio.

```powershell
cargo run --release
```

Se o linker mostrar o erro LNK1104, o caminho da pasta é longo demais. Mova o projeto para uma pasta de caminho curto.

Para gerar a versão para distribuir (testes, licenças, executável sem dependências e o zip em `dist`):

```powershell
.\release.ps1
```

## Testes

```powershell
cargo test
```

Os testes de formatos usam o `ffmpeg` e são pulados só se ele não estiver instalado. Os que usam a interface e a placa de som estão descritos em `src/ui_tests.rs`; `tools/demo.ps1` gera as músicas de exemplo que eles usam.

## Onde ficam os dados

Ajustes, playlists, a fila, o índice da biblioteca e o que você ouviu (`listens.jsonl`) ficam em `.sixhz`, na sua pasta de usuário, com cópias diárias dos ajustes em `backup` e os erros em `sixhz.log`. Nada disso sai do computador, a não ser o que o controle pelo celular mostra aos aparelhos da sua rede e as músicas que você manda tocar numa caixa ou no celular. Para a internet só vai o que você liga em Ajustes: a música que está tocando, para o Discord; a busca da capa dela, no Deezer ou na Apple Music; o título e o artista, para buscar a letra em lrclib.net; o nome do artista e do álbum, para as biografias, os créditos e as resenhas; e o que você ouviu, para o seu Last.fm. E, claro, o que você pede aos seus servidores, ao Qobuz e ao Tidal. Só uma janela do sixhz abre por vez; abrir de novo traz a que já existe para a frente. O programa só altera os arquivos de música quando você pede: para corrigir as informações no celular, organizar as pastas ou mandar repetidas para a Lixeira.

## Código

| Arquivo | Conteúdo |
| --- | --- |
| `source.rs` | De onde vem a música; um serviço novo implementa `MusicSource` |
| `servers.rs`, `servers_page.rs`, `reach.rs`, `blocks.rs` | Os servidores de música: Subsonic, Jellyfin e WebDAV |
| `streaming.rs`, `streaming_page.rs`, `qobuz.rs`, `tidal.rs` | As contas do Qobuz e do Tidal |
| `vault.rs` | Senhas e sessões, no cofre do sistema |
| `about.rs` | Biografias, créditos e resenhas |
| `convert.rs`, `convert_page.rs` | O conversor |
| `decode.rs` | Áudio codificado para PCM |
| `dsd.rs` | Arquivos DSF e DFF, para PCM, DoP ou DSD nativo |
| `eq.rs`, `eq_page.rs` | Equalizador e balanço, e a página deles |
| `effect.rs` | Slowed + reverb: a velocidade e o reverb |
| `room.rs`, `room_page.rs` | Correção de sala por convolução |
| `shape.rs`, `shape_page.rs`, `speakers.rs` | Filtro, dither, loudness, atraso das caixas e subwoofer |
| `origin.rs`, `spectrum.rs` | Detector de falso hi-res e espectrograma |
| `rip.rs` | Conferência no AccurateRip |
| `cue.rs`, `sacd.rs`, `dst.rs` | Álbuns em um arquivo só: CUE e ISO de SACD, e a compressão DST |
| `blend.rs`, `onward.rs` | Crossfade, e o que vem depois do álbum ou da pasta |
| `output.rs` | PCM para o dispositivo, por WASAPI (no Android, por AAudio) |
| `asio.rs` | PCM e DSD para os drivers ASIO |
| `signal.rs` | O caminho do som na tela |
| `player.rs` | Controles e threads de áudio |
| `queue.rs` | Fila, ordem aleatória e repetição |
| `library.rs` | Leitura das pastas, álbuns e busca |
| `listens.rs` | O que foi ouvido e as contas da retrospectiva |
| `recap.rs` | A página da retrospectiva |
| `smart.rs`, `smart_page.rs`, `rules.rs` | Playlists que se montam sozinhas, e as com a regra de quem ouve |
| `hotkeys.rs` | Os atalhos globais do Windows |
| `game.rs` | O modo jogo: abaixa a música com a voz do Discord |
| `theme.rs` | As cores de cada tema |
| `sound.rs` | Análise do som e músicas parecidas |
| `vibe.rs` | A página "Mesma vibe" |
| `store.rs`, `files.rs` | Gravação dos dados, cópias e reparo |
| `log.rs` | O registro de erros |
| `covers.rs` | Capas |
| `open.rs` | Músicas abertas pelo Explorador ou arrastadas |
| `remote.rs`, `remote.html` | Controle pelo celular |
| `sync.rs`, `sync_pc.rs` | Playlists, notas e o que foi ouvido, iguais no celular e no PC |
| `lastfm.rs` | O que foi ouvido, para o Last.fm |
| `party.rs`, `party.html` | A fila compartilhada com os amigos |
| `card.rs` | O card para compartilhar e a imagem da retrospectiva |
| `social.rs` | As telas dessas três no PC |
| `link.rs`, `client.rs` | O que o app do Android e o PC dizem um ao outro, e o lado do celular |
| `android/` | O app para Android: as telas, a saída AAudio, a ponte com o Java e o serviço que toca com a tela desligada |
| `cast.rs`, `cast_media.rs` | Aparelhos na rede e Google Cast: busca, controle e o servidor das músicas |
| `dlna.rs`, `airplay.rs`, `lan.rs` | DLNA e AirPlay |
| `window.rs` | Tamanho e lugar da janela |
| `app.rs`, `pages.rs`, `widgets.rs` | Interface |

## Licença

O sixhz é software livre, sob a [GPL-3.0](LICENSE): você pode usar, estudar, mudar e distribuir, e quem distribuir uma versão modificada precisa abrir o código dela sob a mesma licença. Vem sem garantia. Os componentes de outros autores e as licenças deles estão em [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) e, no Android, em [android/THIRD-PARTY-NOTICES.txt](android/THIRD-PARTY-NOTICES.txt).

Qobuz, Tidal, Discord, Deezer, Apple Music, Google Cast, AirPlay, ASIO e os outros nomes citados são marcas dos seus donos, que não têm ligação com este projeto.
