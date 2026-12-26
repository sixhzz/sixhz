# Novidades

## 0.15.0

Nos dois, nos modos básico e avançado:

- "Todas as músicas", em Automáticas: a biblioteca inteira numa playlist que se atualiza sozinha.

Nos dois, só no modo avançado:

- Slowed + reverb: toque qualquer música mais lenta e mais grave, ou acelerada, com reverb à escolha. Fica no Equalizador (no celular, em Som). O conversor salva uma cópia que toca assim, sem mudar a original.
- Retrospectiva em imagem: minutos, músicas e artistas mais ouvidos num card do tamanho dos stories.

No celular, nos dois modos:

- Baixar tudo: na aba No PC, um toque leva a biblioteca inteira pelo Wi-Fi, sem cabo. Antes, ele mostra o tamanho e o espaço livre, e avisa se não couber.

No PC, só no modo avançado:

- Playlist com a sua regra: escolha palavras, notas, quantas vezes ouviu, há quanto tempo, qualidade e ordem, e ela se monta e se atualiza sozinha. Fica em Automáticas.
- Atalhos globais: controle a música dentro de um jogo ou com qualquer programa aberto, com as teclas que você escolher. Vem desligado.
- Modo jogo: a música abaixa quando alguém fala no Discord e volta depois. Vem desligado.

## 0.14.1

No PC:

- Ajustes de cara nova: cada assunto num quadro (Geral, Reprodução, Biblioteca, Saída de áudio, Qualidade do som, Internet e conexões, Atalhos e Sobre), com os nomes no topo para ir direto a cada um. No modo básico, só aparecem os do básico.
- O Discord não pede mais Application ID: o sixhz já vem com o dele. É só ligar "Mostrar no Discord o que estou ouvindo", no modo avançado.

No celular:

- Ajustes de cara nova também: Geral, Reprodução, Som e saída, Biblioteca, Internet e conexões e Sobre, cada um num quadro, com os nomes no topo para ir direto a cada um. Nos dois modos.

## 0.14.0

Nos dois, nos modos básico e avançado:

- Músicas do seu servidor: Subsonic, Navidrome, Jellyfin e WebDAV entram na biblioteca. As senhas ficam no cofre do sistema. No celular, também as pastas de rede (SMB); no PC, elas entram em Pastas de música.

Nos dois, só no modo avançado:

- Som pela sensação: mais grave, mais corpo, voz mais na frente, menos chiado e mais ar, por cima do equalizador.
- Upsampling: dobra a taxa de cada música até onde você deixar e o DAC aceitar, com o filtro de reamostragem escolhido.
- Tocar em aparelhos Chromecast, DLNA e AirPlay. O AirPlay é o da primeira geração: HomePod, Apple TV e aparelhos com senha ainda não tocam.
- Biografia do artista, créditos e resenhas, da Wikipedia, do MusicBrainz e do CritiqueBrainz. Vem desligado, porque usa a internet.
- Qobuz e Tidal, com a sua conta e um aplicativo registrado em seu nome. O Qobuz toca no sixhz; o Tidal mostra as favoritas e abre o app dele, porque não permite que outros apps toquem as faixas inteiras.
- Conversor: MP3, FLAC e WAV, com as informações e a capa. Os originais não são mudados, e as cópias sem perda são conferidas amostra por amostra.

PC, só no modo avançado:

- ASIO: o som vai direto para o driver do DAC, sem passar pelo Windows. Cada driver tem um volume só dele, que começa baixo, porque o do Windows não vale ali.

## 0.13.0

Tudo no modo avançado, menos tocar os álbuns em arquivo único, que vale também no básico.

Nos dois:

- Análise do arquivo: diz quando um FLAC parece ser um MP3 convertido e quando um arquivo de 24 bits só tem 16. A primeira é uma estimativa pelo espectro; a segunda é exata.
- Espectrograma: o gráfico de frequências de cada faixa.
- AccurateRip: confere se um álbum ripado ficou igual ao CD original. Só usa a internet quando você aperta o botão.
- Álbuns em um arquivo só: CUE com FLAC, WAV ou outro, e ISO de SACD. Arquivos DFF com compressão DST também tocam.
- Filtro de reamostragem: fase linear, fase mínima ou corte suave. No PC, vale no modo exclusivo.
- Dither: TPDF, TPDF agudo, noise shaping ou nenhum.
- Compensação de loudness: mais graves e agudos conforme o volume baixa.
- Um equalizador para cada saída, que troca sozinho quando você muda de fone, caixa ou DAC.

PC:

- Atraso por caixa, em milissegundos, e inversão de polaridade.
- Corte para subwoofer, em dispositivos com saída separada para ele.

Android:

- No Android 11 ou mais novo, os álbuns em CUE e ISO pedem um acesso a mais aos arquivos, nos Ajustes do modo avançado. Sem ele, o resto funciona igual.

## 0.12.0

Nos dois, no modo avançado:

- Last.fm: registra no seu perfil o que você ouve. Precisa de uma chave sua, gratuita. Sem internet, guarda e envia depois.
- Fila compartilhada: os amigos no mesmo Wi-Fi leem um código e adicionam músicas ao fim da fila, pelo navegador do celular deles.
- Card para compartilhar: uma imagem com a capa e o nome da música, no tamanho dos stories.

Android, nos modos básico e avançado:

- Baixar do PC para o celular: álbuns, playlists e músicas, para ouvir fora de casa sem Wi-Fi.
- Widget para a tela inicial, com capa, anterior, tocar e próxima.
- Android Auto: biblioteca, playlists e fila na tela do carro, e pedidos por voz.

## 0.11.0

Nos dois:

- Quando o álbum ou a pasta acaba, a música segue para o próximo. Dá para mudar em Reprodução. Nos modos básico e avançado.
- Transição entre as músicas (crossfade), de 2 a 12 segundos. Faixas seguidas do mesmo álbum continuam sem pausa e sem mistura. No modo avançado.
- Correção de sala: um arquivo de impulso (WAV) corrige o som das caixas ou do fone. No modo avançado.
- Arquivos DSD (DSF e DFF), convertidos para PCM nos dois modos. No avançado, também por DoP no modo exclusivo do PC e, no DAC direto do celular, por DoP ou DSD nativo.
- Arquivos com mais de 2 canais: vão inteiros para o DAC que tem os canais, e nos outros são misturados em 2, sem distorcer. Nos modos básico e avançado.

## 0.10.0

Nos dois:

- Playlists automáticas: mais tocadas do mês e de sempre, nunca ouvidas, adicionadas recentemente, esquecidas, com 4 ou 5 estrelas e em alta resolução. Dá para salvar uma como playlist comum. Nos modos básico e avançado.
- Músicas repetidas: acha a mesma música em formatos ou pastas diferentes, e você escolhe qual fica. As outras vão para a Lixeira, e as playlists passam a usar a que fica. No modo avançado.

Android, no modo avançado:

- Editor de informações: título, artista, álbum, ano, número e capa, de uma música ou do álbum todo. O som do arquivo não é alterado.
- Letras, acompanhando a música: do arquivo, de um .lrc ao lado dele, do PC e, para quem ligar, de lrclib.net.
- Retrospectiva: o resumo do que você ouviu no celular e no PC.

## 0.9.0

Nos dois:

- Modo do app, nos Ajustes: no básico, só tocar, biblioteca, fila, playlists e volume, sem carregar o resto; no avançado, tudo. Trocar de modo não apaga nenhum ajuste.
- Celular e PC iguais: playlists, favoritas, notas, contagem de plays e tempo ouvido passam de um para o outro sozinhos, pelo Wi-Fi. O equalizador e os perfis de som também, para quem ligar.
- Volume máximo para cada saída, para proteger o ouvido.
- Notas de 1 a 5 estrelas.
- As playlists continuam inteiras quando os arquivos mudam de pasta ou de nome.

Android:

- A música continua quando o app é fechado nos apps recentes, com o controle na notificação.
- Playlists: criar, mudar e tocar.
- Biblioteca por pastas.
- O codec do Bluetooth (LDAC, aptX, AAC ou SBC) no Caminho do som, nos celulares que o dizem.

## 0.8.0

Android:

- Tocar tudo e Aleatório na biblioteca do celular e do PC, em cada artista, em cada álbum e na busca.
- Saída escolhida no app: alto-falante, fone com fio, Bluetooth, USB, DAC direto ou o PC, que continua a fila do ponto em que ela estava.
- DAC USB direto: sem o mixer do Android e sem a reamostragem dele, na taxa e nos bits do arquivo, com volume próprio que começa baixo.
- Controle do que toca no PC: capa, fila, volume e favorita.
- Página Som: equalizador gráfico e paramétrico, com a curva que se move com o dedo, predefinições com nome, perfis do AutoEQ, crossfeed, balanço e volume igual.
- Taxa de saída automática, igual à do Android ou fixa.

Windows:

- O app do celular vê e muda a fila do PC, e passa a música de um para o outro.

## 0.7.2 (Android)

- Corrige de vez o som no celular: o sixhz tomava por erro a resposta do Android que dizia que o som foi aceito.

## 0.7.1 (Android)

- Corrige o aviso "O som do celular parou de responder" ao dar play, que aparecia mais com as músicas do PC. Se o som falhar, o aviso agora diz a causa.

## 0.7.0

- Novo app sixhz para Android, que toca as músicas do celular e, pelo Wi-Fi, as do PC: ligue o controle pelo celular nos Ajustes do PC e digite no app o mesmo código de 6 números.

## 0.6.0

- O controle pelo celular agora também toca a música no próprio aparelho: ligue "Ouvir neste aparelho" na página, e o celular, o tablet ou o Switch passa a tocar a fila no lugar do PC.

## 0.5.3

- Mais leve: as músicas novas são analisadas aos poucos, sem pesar no computador, lendo cada arquivo uma vez só; a janela não se redesenha à toa tocando ou em pausa; e o programa abre sem carregar o que ainda não precisa.

## 0.5.2

- Logo nova: uma onda com as suas seis amostras, o desenho do som digital, em âmbar, rosa e violeta. Novo ícone do programa.

## 0.5.1

- O Discord agora mostra a capa do álbum, buscada no Deezer ou na Apple Music (dá para desligar nos Ajustes).

## 0.5.0

- Letra das músicas, sincronizada com a música, do arquivo .lrc, das etiquetas ou, se você permitir, de lrclib.net.
- Organizar músicas novas: nos Ajustes, as músicas soltas numa pasta de música vão para Artista\Álbum, as repetidas para a Lixeira depois da sua revisão, e dá para desfazer.
- Mostra no seu perfil do Discord a música que está tocando (opcional, com o seu próprio Application ID).
- Timer para dormir: a lua na barra do player para a música em 15, 30, 45 min ou 1 hora (com o som baixando aos poucos), no fim da música ou do álbum.
- Mini player: uma janela pequena sempre à frente das outras, com capa e controles (Ctrl+Shift+M).

## 0.4.0

- Taxa de saída nos Ajustes: quando o dispositivo recusa a taxa de uma faixa no modo exclusivo, o sixhz converte com alta qualidade para a melhor taxa que ele aceita, em vez de passar ao mixer do Windows; também dá para escolher sempre uma taxa.
- Equalizador paramétrico com até 10 filtros (pico, graves e agudos) e importação de perfis do AutoEQ.
- Crossfeed para fones (Suave, Padrão, Forte) na página Equalizador, baseado no bs2b.
- Medidor de nível do som que sai, com aviso quando o som clipa na faixa.
- Faixa dinâmica (DR) de cada álbum na página do álbum e janela "Detalhes do arquivo" no menu da faixa.

## 0.3.4

- Verificar arquivos nos Ajustes: lê a biblioteca inteira em segundo plano e aponta os arquivos danificados (assinatura MD5 do FLAC, erros de decodificação e arquivos cortados).
- Controle pelo celular: navegadores que não guardam cookies, como o de um videogame, entram com o código de 6 números e continuam conectados.

## 0.3.3

- Filtros de qualidade em Faixas e Álbuns (alta resolução, sem perdas, com perdas), com a contagem de cada um, e etiqueta MP3/AAC nos álbuns com perdas.

## 0.3.2

- Caminho do sinal detalhado: ao clicar na qualidade, cada etapa do arquivo até a saída aparece com uma cor que diz se o som é alterado.

## 0.3.1

- Volume igual entre faixas, em Ajustes: por faixa, por álbum ou automático, pelas etiquetas ReplayGain ou por uma medição feita no seu computador.

## 0.3.0

- No modo exclusivo, músicas em 16 bits com volume abaixo do máximo, equalizador ou balanço saem com mais resolução e não perdem detalhes no volume baixo.
- Controle pelo celular sem câmera: abra o endereço e digite o código de 6 dígitos que aparece em Ajustes.

## 0.2.2

- Toque nas caixas da casa: Google Home, Nest e outros aparelhos com Google Cast aparecem em Ajustes, em "Saída de áudio", no grupo "Caixas na rede". Escolha uma e a música continua nela, do mesmo ponto. Tocar, pausar, avançar, voltar, a posição e o volume funcionam pelo sixhz, pelo celular, pelas teclas de mídia e pela barra de tarefas. A barra do player mostra em qual caixa está tocando; escolher de novo uma saída do PC traz a música de volta.
- O que toca na caixa conta na retrospectiva.

## 0.2.1

- Passe o mouse sobre o sixhz na barra de tarefas: embaixo da miniatura há botões para voltar, tocar ou pausar e avançar.
- Cada nome de uma faixa com vários artistas é um artista de verdade: clique em qualquer um para abrir a página dele, que agora mostra também as participações.

## 0.2.0

**Controle pelo celular**
- Troque a música pelo navegador de qualquer celular, tablet ou computador no mesmo Wi-Fi, sem instalar nada. Ligue em Ajustes e aponte a câmera para o código. Mostra a capa, o tempo, o volume, o que vem a seguir e tem busca.

**Seus dados**
- Uma cópia das playlists, favoritas e ajustes é guardada por dia, e as dez últimas ficam. Se o arquivo se estragar, o sixhz recupera o que der e avisa.
- Músicas que mudaram de pasta ou de disco continuam nas playlists, nas favoritas, na fila e na retrospectiva.
- Um disco desligado no meio da leitura não tira mais músicas da biblioteca.
- "Procurar músicas novas" diz quantas entraram e saíram. Os arquivos que não puderam ser lidos aparecem em Ajustes, com o motivo.
- Se algo der errado, fica anotado em `sixhz.log`, na pasta de dados.

**Som**
- Tirar o fone ou desligar o DAC pausa a música com um aviso, em vez de dar erro a cada clique. O "Padrão do Windows" segue quando você troca o dispositivo padrão.
- Pausar, avançar e mudar o volume não fazem mais estalos.
- Álbuns em AAC tocam sem pausa entre as faixas, e o ALAC é reconhecido como sem perdas.
- Um arquivo com defeito é pulado sem derrubar o som. Músicas colocadas na fila nos últimos segundos da última faixa tocam.
- O áudio tem prioridade no Windows, para não falhar com o computador ocupado.

**Interface**
- Desfazer ao esvaziar a fila, tirar uma faixa da fila ou da playlist, apagar uma playlist ou tirar uma pasta.
- Arraste para reordenar a fila e as playlists. A fila abre na música que está tocando, separada em "Tocando agora", "A seguir" e "Músicas parecidas".
- Renomeie playlists. Clique com o botão direito numa playlist do menu para tocar, renomear ou excluir.
- Ordene as faixas por título, álbum, qualidade ou duração, e os álbuns por artista, título, ano ou data.
- A busca mostra artistas. A página do artista mostra as mais ouvidas.
- Atalhos novos: Shift+setas avançam 10 s, Ctrl+setas mudam o volume, Ctrl+M tira o som, F1 mostra todos. Esc limpa a busca, e o botão voltar do mouse volta.
- O tamanho e o lugar da janela e o tamanho da interface ficam guardados.
- Nome cortado mostra o nome inteiro ao parar o mouse em cima. Título e artista no player levam ao álbum e ao artista.
- Ajustes tem "Sobre", com a versão e as licenças.

**Programa**
- Abra músicas pelo Explorador de Arquivos: clique com o botão direito em uma ou mais faixas e escolha "Abrir com" e o sixhz. Se ele já estiver aberto, as músicas tocam na janela que já existe. pelo Explorador de Arquivos: clique com o botão direito em uma ou mais faixas e escolha "Abrir com" e o sixhz. Se ele já estiver aberto, as músicas tocam na janela que já existe.
- Arraste músicas ou pastas para a janela do sixhz para tocar. As pastas não entram na sua biblioteca: só tocam.
- Funciona em um Windows recém-instalado, sem precisar instalar mais nada.
- A lista dos componentes de outros autores usados no sixhz, com as licenças deles, vem junto com o programa.

## 0.1.0

- Toca FLAC, ALAC, WAV, AIFF, MP3, AAC e Ogg Vorbis.
- Modo exclusivo (WASAPI): o áudio vai direto ao DAC, na resolução original de cada faixa.
- Passa de uma faixa para outra sem pausa, quando as duas têm o mesmo formato.
- Mostra o caminho real do som e só diz "bit-perfect" quando nada é alterado.
- Biblioteca por álbum, artista e faixa, com busca que ignora acentos.
- Fila, ordem aleatória, repetição, favoritas, playlists e histórico. Ao abrir, a fila volta pausada no ponto em que parou.
- Retrospectiva: minutos ouvidos, músicas, artistas e álbuns mais tocados e as horas em que você mais ouve, por mês, por ano ou desde o começo.
- Mesma vibe: escolha uma música e veja as que soam parecido na sua biblioteca. A análise do som é feita no seu computador, uma vez por música.
- Continua sozinho: quando a fila está acabando, entram músicas na vibe da última que você escolheu. Dá para desligar em Ajustes.
- Equalizador de 10 faixas, com predefinições, e balanço entre esquerda e direita. Desligado e no centro, o som não é alterado.
- Oito temas de cores, em Ajustes.
- Teclas de mídia do teclado e painel de mídia do Windows.
- Conta Qobuz: mostra seus álbuns, faixas e artistas favoritos do Qobuz.
