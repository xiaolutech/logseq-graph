(ns corpus-parity
  "Capture what the official Logseq graph parser makes of a corpus, as a fixture.

  Run through `scripts/capture_corpus_parity.sh`, never by hand: it clones the parser at the
  pinned commit and parses either the pinned `logseq/docs` tag (`digest` mode) or the repository's
  small MIT-licensed `fixtures/corpus/public-graph` (`detailed` mode), so every fixture belongs to
  one reproducible revision pair.

  In `digest` mode, one row per page holds the page's path, official name, content-block count,
  the legacy order-independent `digest`, plus ordered tree and reference digests
  (`structure_digest`, `tree_digest`, `refs_digest`, `block_refs_digest`, `aliases_digest`,
  `page_tags_digest`). `crates/graph/tests/corpus_parity.rs` recomputes the same facts from this
  repository's projection and compares.

  In `detailed` mode (only for the repository's own MIT-licensed public fixture), each page also
  records explicit `aliases`, `page_tags`, `namespace`, and `block_tree` entries (including
  `path_refs`), and the top-level fixture records `no_file_pages` split into `builtin_seeded` and
  `derived`.

  Setting `LOGSEQ_CORPUS_TEXTS` in `digest` mode adds each page's block texts to the output. That
  output is corpus text under AGPL-3.0, so it is for attribution only and never belongs in this
  repository's tree.

  Definitions that live here and must match `crates/graph/tests/corpus_parity.rs` byte for byte:

  - **Content block.** A block that is neither a page entity (`:block/name`) nor a page's pre-block
    (`:block/pre-block?`).
  - **Preorder reconstruction.** Blocks are grouped by `:block/parent` and siblings under each
    parent are ordered by `:block/left` (the unique head's `:block/left` lies outside the sibling
    set; each successor's `:block/left` is its predecessor). Walking depth-first from the page
    entity assigns 0-based `preorder`, `depth`, `parent` (`nil` at top level), and `sibling_index`.
  - **Normalized text.** The block's own text with a leading Markdown heading marker (`#{1,6} `)
    removed.
  - **Legacy `digest`.** Wrapping sum, modulo 2^64, of `fnv1a64(normalized(text))` across content
    blocks, as 16 lowercase hex digits (order-independent; preserved for backward compatibility).
  - **Ordered digests.** FNV-1a 64-bit over canonical newline-terminated records in preorder:
    - `structure_digest`: `\"{preorder}\\t{depth}\\t{parent_or_dash}\\t{sibling_index}\\n\"`
    - `tree_digest`: `\"{preorder}\\t{depth}\\t{parent_or_dash}\\t{sibling_index}\\t{hex64(fnv1a64(normalized(text)))}\\n\"`
    - `refs_digest`: `\"{preorder}\\t{ref1}\\x1f{ref2}...\\n\"` for blocks with >= 1 `:block/name` ref
    - `block_refs_digest`: `\"{preorder}\\t{uuid1}\\x1f{uuid2}...\\n\"` for blocks with >= 1 `:block/uuid` ref
    - `aliases_digest`: `fnv1a64` over `\\n`-joined sorted unique `:block/alias` `:block/name`s
    - `page_tags_digest`: `fnv1a64` over `\\n`-joined sorted unique `:block/tags` `:block/name`s"
  (:require [logseq.graph-parser.cli :as gp-cli]
            [clojure.string :as string]
            [datascript.core :as d]
            ["fs" :as fs]
            ["path" :as path]))

(def offset-basis (js/BigInt "14695981039346656037"))
(def prime (js/BigInt "1099511628211"))
(def mask (js/BigInt "18446744073709551615"))

(def builtin-seeded-names
  "No-file page entities seeded by `logseq/og` regardless of graph contents."
  #{"a" "b" "c"
    "canceled" "cancelled" "card" "contents"
    "doing" "done" "favorites" "in-progress"
    "later" "now" "todo" "wait" "waiting"})

(defn fnv1a64
  "FNV-1a over the UTF-8 bytes of `text`, as an unsigned 64-bit BigInt."
  [text]
  (let [bytes (js/Buffer.from text "utf8")]
    (loop [index 0 hash offset-basis]
      (if (< index (.-length bytes))
        (recur (inc index)
               (bit-and (js/BigInt.asUintN 64 (* (bit-xor hash (js/BigInt (aget bytes index))) prime))
                        mask))
        hash))))

(defn hex64 [value]
  (let [digits (.toString value 16)]
    (str (apply str (repeat (- 16 (count digits)) "0")) digits)))

(def heading-marker #"^#{1,6} ")

(defn normalized [text]
  (string/replace text heading-marker ""))

(defn order-siblings
  "Order sibling entities sharing one `:block/parent` using their `:block/left` chain."
  [page-path parent-id sibs]
  (let [sib-ids (set (map :db/id sibs))
        by-left (group-by #(some-> (:block/left %) :db/id) sibs)
        heads (remove #(sib-ids (some-> (:block/left %) :db/id)) sibs)]
    (when (not= 1 (count heads))
      (throw (js/Error. (str page-path ": expected 1 sibling head under parent " parent-id
                             ", got " (count heads)))))
    (loop [curr (first heads)
           acc []
           seen #{}]
      (let [cid (:db/id curr)]
        (when (seen cid)
          (throw (js/Error. (str page-path ": cycle in :block/left at " cid))))
        (let [nexts (get by-left cid)]
          (cond
            (> (count nexts) 1)
            (throw (js/Error. (str page-path ": branching :block/left at " cid)))
            (= (count nexts) 1)
            (recur (first nexts) (conj acc curr) (conj seen cid))
            :else
            (let [ordered (conj acc curr)]
              (when (not= (count ordered) (count sibs))
                (throw (js/Error. (str page-path ": disconnected :block/left under parent " parent-id
                                       " (" (count ordered) " of " (count sibs) ")"))))
              ordered)))))))

(defn ordered-content-blocks
  "Reconstruct the ordered preorder tree of content blocks for `page-id`."
  [db page-id page-path]
  (let [all-blocks (->> (d/q '[:find ?b
                               :in $ ?page
                               :where
                               [?b :block/page ?page]
                               [(missing? $ ?b :block/name)]]
                             db page-id)
                        (map first)
                        (map #(d/entity db %)))
        by-parent (group-by #(some-> (:block/parent %) :db/id) all-blocks)
        entries (atom [])
        visited (atom 0)]
    (letfn [(walk [parent-id depth parent-preorder]
              (when-let [raw-sibs (seq (get by-parent parent-id))]
                (let [ordered (order-siblings page-path parent-id raw-sibs)]
                  (swap! visited + (count ordered))
                  (let [content-sibs (remove :block/pre-block? ordered)]
                    (doseq [[sib-idx block] (map-indexed vector content-sibs)]
                      (let [my-preorder (count @entries)]
                        (swap! entries conj {:entity block
                                             :preorder my-preorder
                                             :depth depth
                                             :parent parent-preorder
                                             :sibling-index sib-idx})
                        (walk (:db/id block) (inc depth) my-preorder)))))))]
      (walk page-id 0 nil)
      (when (not= @visited (count all-blocks))
        (throw (js/Error. (str page-path ": visited " @visited " of " (count all-blocks) " blocks"))))
      @entries)))

(defn page-digest [texts]
  (hex64 (reduce (fn [sum text] (bit-and (js/BigInt.asUintN 64 (+ sum (fnv1a64 text))) mask))
                 (js/BigInt 0)
                 texts)))

(defn structure-digest [blocks]
  (hex64
   (fnv1a64
    (apply str
           (for [{:keys [preorder depth parent sibling-index]} blocks]
             (str preorder "\t" depth "\t" (if (some? parent) parent "-") "\t" sibling-index "\n"))))))

(defn tree-digest [blocks]
  (hex64
   (fnv1a64
    (apply str
           (for [{:keys [entity preorder depth parent sibling-index]} blocks]
             (str preorder "\t" depth "\t" (if (some? parent) parent "-") "\t" sibling-index "\t"
                  (hex64 (fnv1a64 (normalized (or (:block/content entity) "")))) "\n"))))))

(defn block-page-refs [entity]
  (->> (:block/refs entity)
       (keep :block/name)
       distinct
       sort
       vec))

(defn block-uuid-refs [entity]
  (->> (:block/refs entity)
       (remove :block/name)
       (keep #(some-> (:block/uuid %) str string/lower-case))
       distinct
       sort
       vec))

(defn block-path-refs [entity]
  (->> (:block/path-refs entity)
       (keep :block/name)
       distinct
       sort
       vec))

(defn refs-digest [blocks]
  (hex64
   (fnv1a64
    (apply str
           (for [{:keys [entity preorder]} blocks
                 :let [refs (block-page-refs entity)]
                 :when (seq refs)]
             (str preorder "\t" (string/join "\u001f" refs) "\n"))))))

(defn block-refs-digest [blocks]
  (hex64
   (fnv1a64
    (apply str
           (for [{:keys [entity preorder]} blocks
                 :let [refs (block-uuid-refs entity)]
                 :when (seq refs)]
             (str preorder "\t" (string/join "\u001f" refs) "\n"))))))

(defn list-digest [items]
  (hex64 (fnv1a64 (string/join "\n" items))))

(defn corpus-page?
  "A page file this capture and this repository both claim: Markdown under `pages` or `journals`."
  [relative]
  (and (or (string/starts-with? relative "pages/") (string/starts-with? relative "journals/"))
       (string/ends-with? relative ".md")))

(defn -main []
  (let [graph-dir (or (.-LOGSEQ_CORPUS_GRAPH js/process.env)
                      (throw (js/Error. "LOGSEQ_CORPUS_GRAPH is not set")))
        output (or (.-LOGSEQ_CORPUS_OUTPUT js/process.env)
                   (throw (js/Error. "LOGSEQ_CORPUS_OUTPUT is not set")))
        parser-commit (.-LOGSEQ_CORPUS_PARSER_COMMIT js/process.env)
        mode (or (not-empty (.-LOGSEQ_CORPUS_MODE js/process.env)) "digest")
        detailed? (= mode "detailed")
        with-texts? (boolean (seq (.-LOGSEQ_CORPUS_TEXTS js/process.env)))
        corpus-tag (.-LOGSEQ_CORPUS_TAG js/process.env)
        corpus-label (.-LOGSEQ_CORPUS_LABEL js/process.env)
        _ (when with-texts?
            (println "warning: --with-texts copies corpus text; keep the output out of this repository"))
        _ (println "fnv1a64 vectors"
                   (pr-str {"hello" (hex64 (fnv1a64 "hello")) "a" (hex64 (fnv1a64 "a"))}))
        {:keys [conn files]} (gp-cli/parse-graph graph-dir {:verbose false})
        db @conn
        graph-root (path/resolve graph-dir)
        pages (->> (d/q '[:find ?b :where [?b :block/name] [?b :block/file]] db)
                   (map first)
                   (map (fn [eid]
                          (let [entity (d/entity db eid)
                                relative (path/relative graph-root
                                                        (:file/path (:block/file entity)))]
                            [relative entity])))
                   (filter (comp corpus-page? first))
                   (sort-by first)
                   (map (fn [[relative entity]]
                          (let [blocks (ordered-content-blocks db (:db/id entity) relative)
                                texts (map (comp normalized #(or (:block/content %) "") :entity) blocks)
                                page-aliases (->> (:block/alias entity) (keep :block/name) distinct sort vec)
                                page-tags (->> (:block/tags entity) (keep :block/name) distinct sort vec)
                                namespace-name (some-> (:block/namespace entity) :block/name)
                                base {:path relative
                                      :name (:block/original-name entity)
                                      :blocks (count blocks)
                                      :digest (page-digest texts)
                                      :structure_digest (structure-digest blocks)
                                      :tree_digest (tree-digest blocks)
                                      :refs_digest (refs-digest blocks)
                                      :block_refs_digest (block-refs-digest blocks)
                                      :aliases_digest (list-digest page-aliases)
                                      :page_tags_digest (list-digest page-tags)}]
                            (cond-> base
                              with-texts? (assoc :texts (vec texts))
                              detailed?
                              (assoc :aliases page-aliases
                                     :page_tags page-tags
                                     :namespace namespace-name
                                     :block_tree
                                     (mapv (fn [{:keys [entity preorder depth parent sibling-index]}]
                                             {:preorder preorder
                                              :depth depth
                                              :parent parent
                                              :sibling_index sibling-index
                                              :text (normalized (or (:block/content entity) ""))
                                              :refs (block-page-refs entity)
                                              :block_refs (block-uuid-refs entity)
                                              :path_refs (block-path-refs entity)})
                                           blocks))))))
                   vec)
        no-file-names (->> (d/q '[:find ?e :where [?e :block/name] [(missing? $ ?e :block/file)]] db)
                           (map first)
                           (map #(:block/name (d/entity db %)))
                           distinct
                           sort
                           vec)
        source-meta (if detailed?
                      {:parser_repository "https://github.com/logseq/og"
                       :parser_commit parser-commit
                       :parser_entry "logseq.graph-parser.cli/parse-graph"
                       :corpus_kind "public-fixture"
                       :corpus_path (or corpus-label "fixtures/corpus/public-graph")
                       :graph_files_read (count files)
                       :digest "fnv1a64-64 sum over each content block's normalized text"
                       :ordered_digests {:structure_digest "fnv1a64 over preorder, depth, parent, sibling_index rows"
                                         :tree_digest "fnv1a64 over preorder, depth, parent, sibling_index, text_hash rows"
                                         :refs_digest "fnv1a64 over preorder and sorted unique :block/refs page names"
                                         :block_refs_digest "fnv1a64 over preorder and sorted unique :block/refs block UUIDs"
                                         :aliases_digest "fnv1a64 over newline-joined sorted unique :block/alias names"
                                         :page_tags_digest "fnv1a64 over newline-joined sorted unique :block/tags names"}
                       :normalization ["a leading Markdown heading marker (1-6 #, then one space) is removed from each block text"
                                       "a page's pre-block and the page entity itself are not content blocks"
                                       "block preorder is reconstructed per page by grouping on :block/parent and walking :block/left"]
                       :non_comparable ["block_path_refs: logseq-graph does not project :block/path-refs"
                                        "builtin_seeded_pages: logseq/og seeds 16 built-in no-file pages regardless of graph contents"]}
                      {:parser_repository "https://github.com/logseq/og"
                       :parser_commit parser-commit
                       :parser_entry "logseq.graph-parser.cli/parse-graph"
                       :corpus_repository "https://github.com/logseq/docs"
                       :corpus_tag corpus-tag
                       :graph_files_read (count files)
                       :digest "fnv1a64-64 sum over each content block's normalized text"
                       :ordered_digests {:structure_digest "fnv1a64 over preorder, depth, parent, sibling_index rows"
                                         :tree_digest "fnv1a64 over preorder, depth, parent, sibling_index, text_hash rows"
                                         :refs_digest "fnv1a64 over preorder and sorted unique :block/refs page names"
                                         :block_refs_digest "fnv1a64 over preorder and sorted unique :block/refs block UUIDs"
                                         :aliases_digest "fnv1a64 over newline-joined sorted unique :block/alias names"
                                         :page_tags_digest "fnv1a64 over newline-joined sorted unique :block/tags names"}
                       :normalization ["a leading Markdown heading marker (1-6 #, then one space) is removed from each block text"
                                       "a page's pre-block and the page entity itself are not content blocks"
                                       "block preorder is reconstructed per page by grouping on :block/parent and walking :block/left"]
                       :non_comparable ["derived_no_file_entities: logseq/og parses 20 .org files, 3 root .md files, 1 whiteboard .edn, config, and 16 built-in seeded pages alongside the 274 Markdown pages"
                                        "block_path_refs: logseq-graph does not project :block/path-refs"]})
        fixture (cond-> {:source source-meta
                         :pages pages}
                  detailed?
                  (assoc :no_file_pages
                         {:builtin_seeded (vec (filter builtin-seeded-names no-file-names))
                          :derived (vec (remove builtin-seeded-names no-file-names))}))]
    (println "corpus pages" (count pages)
             "blocks" (reduce + (map :blocks pages)))
    (fs/writeFileSync output (str (js/JSON.stringify (clj->js fixture) nil 2) "\n"))))

(-main)
