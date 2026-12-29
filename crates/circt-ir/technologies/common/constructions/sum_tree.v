/// Adds words with a tree of adders. Full adders in logic take three rows to two: none of them
/// with COMPRESS 0, one row of them in front of each adder with 1, and with 2 as many as leave
/// one adder. A single is a bit that the carry input of an adder can take.
module \$sum_tree #(
	parameter WIDTH = 1, TERMS = 1, COMPRESS = 0,
	parameter [TERMS-1:0] NEGATIVE = 0,
	parameter [TERMS-1:0][WIDTH-1:0][15:0] NETS = 0
) (
	input [TERMS-1:0][WIDTH-1:0] T,
	output [WIDTH-1:0] Y
);
	localparam ROW = 0, CONSTANT = 1, SINGLE = 2, SINGLE_BELOW_ONES = 3, SINGLE_SIGN = 4;
	typedef struct packed {
		integer count;
		logic [TERMS-1:0][15:0] terms;
	} members_t;

	function automatic [15:0] net(input integer term, place);
		return NETS[term][place] ^ NEGATIVE[term];
	endfunction

	/// A word that repeats one bit above its lowest place adds that place alone.
	function automatic [3:0] kind(input integer term);
		integer place;
		logic is_constant, repeats;
		is_constant = net(term, 0) < 2;
		repeats = WIDTH > 1;
		for (place = 1; place < WIDTH; place = place + 1) begin
			is_constant = is_constant && net(term, place) < 2;
			repeats = repeats && net(term, place) == net(term, 1);
		end
		if (is_constant) return CONSTANT;
		if (!repeats) return ROW;
		if (net(term, 1) == 0) return SINGLE;
		if (net(term, 1) == 1) return SINGLE_BELOW_ONES;
		return net(term, 1) == net(term, 0) ? SINGLE_SIGN : ROW;
	endfunction

	function automatic [TERMS-1:0][3:0] kinds(input integer terms);
		integer term;
		for (term = 0; term < terms; term = term + 1) kinds[term] = kind(term);
	endfunction
	localparam [TERMS-1:0][3:0] KINDS = kinds(TERMS);

	/// What the constant words and the complements add.
	function automatic [WIDTH-1:0] constant(input integer terms);
		integer term, place;
		logic [WIDTH-1:0] word;
		constant = 0;
		for (term = 0; term < terms; term = term + 1) begin
			for (place = 0; place < WIDTH; place = place + 1) word[place] = net(term, place);
			constant = constant + NEGATIVE[term];
			if (KINDS[term] == CONSTANT) constant = constant + word;
			if (KINDS[term] == SINGLE_BELOW_ONES) constant = constant - 2;
			if (KINDS[term] == SINGLE_SIGN) constant = constant - 1;
		end
	endfunction

	function automatic members_t members(input are_rows);
		integer term;
		members = 0;
		for (term = 0; term < TERMS; term = term + 1)
			if (KINDS[term] != CONSTANT && (KINDS[term] == ROW) == are_rows) begin
				members.terms[members.count] = term;
				members.count = members.count + 1;
			end
	endfunction
	localparam members_t ROW_TERMS = members(1), SINGLE_TERMS = members(0);

	/// The rows to add before the adders have a carry input for each single.
	function automatic integer missing(input integer rows, singles);
		return singles + 1 > rows ? (singles + 2 - rows) / 2 : 0;
	endfunction

	localparam [WIDTH-1:0] SUM = constant(TERMS);
	localparam AS_ONES = SUM < 1024
		&& ROW_TERMS.count + missing(ROW_TERMS.count, SINGLE_TERMS.count + SUM)
			<= ROW_TERMS.count + 1 + missing(ROW_TERMS.count + 1, SINGLE_TERMS.count);
	localparam WORDS = ROW_TERMS.count + !AS_ONES;
	localparam SINGLES = SINGLE_TERMS.count + (AS_ONES ? SUM : 0);
	localparam PADDING = missing(WORDS, SINGLES);
	localparam ROWS = WORDS + PADDING;
	localparam CARRIES = SINGLES > PADDING ? SINGLES - PADDING : 0;
	localparam SAVES = COMPRESS == 2 && ROWS > 2 ? ROWS - 2 : 0;
	localparam STEPS = COMPRESS == 1 ? ROWS / 2 : ROWS - 1 - SAVES;

	/// How many bits a row has below the copies of its highest one.
	function automatic integer active(input integer row);
		integer place;
		active = 0;
		if (row >= WORDS) return row - WORDS < SINGLES && WIDTH > 1;
		for (place = 0; place < WIDTH; place = place + 1)
			if (row == ROW_TERMS.count) begin
				if (SUM[place] != SUM[WIDTH-1]) active = place + 1;
			end else if (net(ROW_TERMS.terms[row], place) != net(ROW_TERMS.terms[row], WIDTH - 1))
				active = place + 1;
	endfunction

	/// The rows by their active width.
	function automatic [ROWS-1:0][15:0] sorted(input integer rows);
		logic [ROWS-1:0][15:0] widths;
		integer row, other, at;
		for (row = 0; row < rows; row = row + 1) widths[row] = active(row);
		for (row = 0; row < rows; row = row + 1) begin
			at = 0;
			for (other = 0; other < rows; other = other + 1)
				at = at + (widths[other] < widths[row] || (widths[other] == widths[row] && other < row));
			sorted[at] = row;
		end
	endfunction
	localparam [ROWS-1:0][15:0] ORDER = sorted(ROWS);

	wire [SINGLES:0] singles;
	wire [ROWS-1:0][WIDTH-1:0] rows;
	wire [ROWS+2*SAVES+STEPS-1:0][WIDTH-1:0] queue;
	genvar at;
	generate
		for (at = 0; at < SINGLE_TERMS.count; at = at + 1) begin : bits
			localparam TERM = SINGLE_TERMS.terms[at];
			assign singles[at] = T[TERM][0] ^ NEGATIVE[TERM] ^ (KINDS[TERM] == SINGLE_SIGN);
		end
		if (AS_ONES && SUM > 0) assign singles[SINGLE_TERMS.count+:SUM] = {SUM{1'b1}};
		assign singles[SINGLES] = 1'b0;

		for (at = 0; at < ROW_TERMS.count; at = at + 1) begin : words
			localparam TERM = ROW_TERMS.terms[at];
			assign rows[at] = T[TERM] ^ {WIDTH{NEGATIVE[TERM]}};
		end
		if (!AS_ONES) assign rows[ROW_TERMS.count] = SUM;
		for (at = 0; at < PADDING; at = at + 1) begin : padding
			assign rows[WORDS+at] = singles[at < SINGLES ? SINGLES - 1 - at : SINGLES];
		end

		for (at = 0; at < ROWS; at = at + 1) begin : order
			assign queue[at] = rows[ORDER[at]];
		end
		for (at = 0; at < SAVES; at = at + 1) begin : saves
			wire [WIDTH-1:0] x = queue[3*at], y = queue[3*at+1], z = queue[3*at+2];
			wire [WIDTH-1:0] carries = (x & y) | (z & (x | y));
			assign queue[ROWS+2*at] = x ^ y ^ z;
			assign queue[ROWS+2*at+1] = {carries, singles[at < CARRIES ? CARRIES - 1 - at : SINGLES]};
		end
		for (at = 0; at < STEPS; at = at + 1) begin : steps
			localparam THREE = COMPRESS == 1 && ROWS - 2 * at >= 3;
			localparam FIRST = 3 * SAVES + (COMPRESS == 1 ? 3 : 2) * at;
			localparam USED = SAVES + (COMPRESS == 1 ? 2 : 1) * at;
			localparam ONE = USED < CARRIES ? CARRIES - 1 - USED : SINGLES;
			localparam NEXT = USED + 1 < CARRIES ? CARRIES - 2 - USED : SINGLES;
			wire [WIDTH-1:0] a, b;
			if (THREE) begin
				wire [WIDTH-1:0] x = queue[FIRST], y = queue[FIRST+1], z = queue[FIRST+2];
				wire [WIDTH-1:0] carries = (x & y) | (z & (x | y));
				assign a = x ^ y ^ z;
				assign b = {carries, singles[ONE]};
			end else begin
				assign a = queue[FIRST];
				assign b = queue[FIRST+1];
			end
			\$add #(.WIDTH(WIDTH)) add (
				.A(a), .B(b), .CI(singles[THREE ? NEXT : ONE]),
				.Y(queue[ROWS+2*SAVES+at]), .CO(), .SIGNED_CO()
			);
		end
	endgenerate
	assign Y = queue[ROWS+2*SAVES+STEPS-1];
endmodule
